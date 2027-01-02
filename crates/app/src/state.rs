//! 应用外壳状态：标签、分屏、会话事件泵与设置域。
//!
//! 所有权口径（ADR-072）：
//! - 会话内核与终端状态仍只在 worker 内产生；UI 只读 [`TerminalSnapshot`]。
//! - 本模块持有可克隆的会话命令句柄、只读帧与界面信号，不持有 PTY 借用。
//! - 所有信号在本模块创建（根组件 owner），组件只读取与派发动作。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nsh_base::{Terminal, TerminalApi};
use nsh_core::element::ElementRef;
use nsh_core::prelude::*;
use zhimaterm_base::theme::ColorScheme;
use zhimaterm_base::{
  font,
  input::{AppAction, CellSide, KeyInput, MouseAction, MouseGesture},
};
use zhimaterm_local::probe::{ProbeEvent, ProbeHandle, ProbeSample};
use zhimaterm_session::agent_hook::AgentHookStore;
use zhimaterm_session::{
  CommandError, ControlEvent, ExitReason, LocalShell, PointerShape, ProgressState, Session, SessionConfig,
  SessionEvent, SessionEvents, SessionExit, SessionTarget, StartupSize,
};
use zhimaterm_terminal::{MarkDirection, SearchDirection, SearchOutcome, TerminalSnapshot, VerticalOvershoot};

/// 左侧会话栏默认宽度：给终端留出主视野，用户仍可拖宽。
pub(crate) const DEFAULT_SIDEBAR_WIDTH: f32 = 280.0;
/// 右侧运行面板默认宽度：够放进程名/端口，又不再挤占终端。
pub(crate) const DEFAULT_RUN_PANEL_WIDTH: f32 = 320.0;

use crate::editor::EditorChoice;
use crate::panes::PaneTree;
use crate::settings::{self, Settings, SettingsValues};
use crate::workspace::{PaneId, SavedNode, SplitAxis, Workspace};

/// 界面模态。只放「开着哪一个」，表单草稿由各模态组件自持。
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum Modal {
  #[default]
  None,
  Settings,
  Theme,
  Shortcuts,
  /// 运行面板的进程详情（entry id）：行数据在 `probe_selected`，与列表高亮同源。
  ProcessDetail(usize),
  #[cfg(windows)]
  WslManager,
  RenameTab(usize),
  ConfirmClose {
    tab: usize,
    pane: Option<PaneId>,
  },
  ConfirmOpenFile {
    editor: EditorChoice,
    path: PathBuf,
    line: Option<u32>,
    column: Option<u32>,
  },
  OpenFileFailed {
    message: String,
  },
}

impl Modal {
  pub fn is_none(&self) -> bool {
    matches!(self, Modal::None)
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelCloseFocus {
  Terminal,
  TerminalSearch,
  SidebarFilter,
  SessionList,
  None,
}

/// WSL 管理弹窗的三个视图（ADR-056）：分发版列表是默认，新增安装与分发版
/// 设置是管理页内叠起的子层。放外壳状态的理由：全局 Esc 子层「退一层」
/// 回列表而不是直接关掉整个弹窗；nsh 没有旧界面的浮层栈，
/// 子模态在此用同一张卡片换页实现（ADR-073 修订）。
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum WslView {
  #[default]
  List,
  Install,
  DistroSettings,
}

/// 会话生命周期状态（侧栏点与提示文案的唯一来源）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionStatus {
  Starting,
  Running,
  Exited(String),
  Failed(String),
  Disconnected(String),
}

impl SessionStatus {
  pub fn is_over(&self) -> bool {
    !matches!(self, SessionStatus::Starting | SessionStatus::Running)
  }
}

/// 会话来源：决定工作区持久化与关闭确认。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionKind {
  Local {
    number: usize,
    cwd: Option<PathBuf>,
  },
  #[cfg(windows)]
  Wsl {
    distro: String,
    number: usize,
  },
}

impl SessionKind {
  pub fn is_local(&self) -> bool {
    true
  }

  /// 文件路径打开只允许本地宿主会话；WSL 的 Linux 路径不能交给宿主编辑器。
  pub fn is_local_host(&self) -> bool {
    matches!(self, Self::Local { .. })
  }
}

/// 运行面板的一行本地进程（树先根序，`depth` 是缩进层级）。
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessRow {
  pub pid: u32,
  pub ppid: u32,
  pub name: String,
  pub command: Option<String>,
  pub exe_path: Option<String>,
  pub rss_bytes: Option<u64>,
  pub depth: usize,
}

/// 侧栏会话行拖拽排序的临时状态：只存在于一次手势内。
#[derive(Clone, Debug, PartialEq)]
pub struct TabDragState {
  pub tab_id: usize,
  pub start_y: f32,
  /// 拖拽开始时可见列表的顺序（id），用于把指针位移换算成目标行。
  pub order: Rc<Vec<usize>>,
  pub start_index: usize,
  pub target_index: usize,
  /// 指针当前位置（页面坐标）：幻影跟随用。
  pub pointer: (f32, f32),
  /// 被拖行的当前宽度：幻影在根部 overlay 里没有父宽度约束，不记会缩成内容宽。
  pub row_width: f32,
}

/// 运行面板的监听端口行。
#[derive(Clone, Debug, PartialEq)]
pub struct PortRow {
  pub port: u16,
  pub pid: u32,
  pub addrs: Vec<String>,
}

/// 临时字号边界（UX-03）：与设置里的终端字号范围一致。
pub const MIN_FONT_SIZE: f32 = 6.0;
pub const MAX_FONT_SIZE: f32 = 72.0;

fn step_font_size(current: f32, delta: i8) -> f32 {
  let step = f32::from(delta.signum());
  (current + step).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
}

fn run_probe_target(run_panel_open: bool, focused_entry: Option<usize>) -> Option<usize> {
  if run_panel_open { focused_entry } else { None }
}

fn probe_stream_is_current(active: &Cell<bool>, generation: &Cell<u64>, stream: u64) -> bool {
  active.get() && generation.get() == stream
}

/// 启动新采样流时只做正向分配；停止/重启都不把 generation 清零，旧流结束
/// 时便无法伪装成当前流，只能按自己的 token 判断。
fn begin_probe_stream(active: &Cell<bool>, generation: &Cell<u64>) -> Option<u64> {
  if active.get() {
    return None;
  }
  let stream = generation.get().wrapping_add(1).max(1);
  generation.set(stream);
  active.set(true);
  Some(stream)
}

fn finish_probe_stream(active: &Cell<bool>, generation: &Cell<u64>, stream: u64) {
  if probe_stream_is_current(active, generation, stream) {
    active.set(false);
  }
}

/// 应用侧待投递输入上限。worker 的命令队列只有 256 条，这里留出一帧以上的
/// 余量；达到上限后显式拒绝并记日志，避免背压期间无限占用内存。
const PENDING_INPUT_LIMIT: usize = 1024;

/// 必须按用户操作顺序送达 worker 的输入。变体保留各自会话命令语义，避免
/// 把 paste 错当成普通文本而绕过 bracketed paste 编码。`PasteSlot` 是异步
/// 剪贴板读取期间的顺序占位，返回文本后才在原位变成 `Paste`。
#[derive(Clone, Debug, PartialEq, Eq)]
enum PendingInput {
  Text(String),
  Key(KeyInput),
  Paste(String),
  Focus(bool),
  Mouse(MouseGesture),
  Copy,
  PasteSlot(u64),
}

impl PendingInput {
  fn kind(&self) -> &'static str {
    match self {
      Self::Text(_) => "text",
      Self::Key(_) => "key",
      Self::Paste(_) => "paste",
      Self::Focus(_) => "focus",
      Self::Mouse(_) => "mouse",
      Self::Copy => "copy",
      Self::PasteSlot(_) => "paste_slot",
    }
  }
}

/// 纯 FIFO 状态机：不持有会话，QueueFull/Closed 的判定由投递闭包交回。
#[derive(Debug)]
struct PendingInputQueue {
  entries: VecDeque<PendingInput>,
  limit: usize,
  closed: bool,
}

impl Default for PendingInputQueue {
  fn default() -> Self {
    Self::new()
  }
}

impl PendingInputQueue {
  fn new() -> Self {
    Self::with_limit(PENDING_INPUT_LIMIT)
  }

  fn with_limit(limit: usize) -> Self {
    debug_assert!(limit > 0);
    Self {
      entries: VecDeque::new(),
      limit,
      closed: false,
    }
  }

  fn push(&mut self, input: PendingInput) -> bool {
    if self.closed {
      return false;
    }
    // 高频文本在队尾合并：背压期间逐条占位会很快撞上限，而文本顺序本身
    // 允许无损拼成一条；其他类型（按键/粘贴/焦点/鼠标）必须保持独立边界。
    let input = match input {
      PendingInput::Text(text) => {
        if let Some(PendingInput::Text(tail)) = self.entries.back_mut() {
          tail.push_str(&text);
          return true;
        }
        PendingInput::Text(text)
      }
      other => other,
    };
    if self.entries.len() >= self.limit {
      return false;
    }
    self.entries.push_back(input);
    true
  }

  fn front(&self) -> Option<&PendingInput> {
    self.entries.front()
  }

  fn pop_front(&mut self) -> Option<PendingInput> {
    self.entries.pop_front()
  }

  fn front_mut(&mut self) -> Option<&mut PendingInput> {
    self.entries.front_mut()
  }

  fn is_empty(&self) -> bool {
    self.entries.is_empty()
  }

  fn len(&self) -> usize {
    self.entries.len()
  }

  fn is_closed(&self) -> bool {
    self.closed
  }

  fn close(&mut self) {
    self.closed = true;
    self.entries.clear();
  }

  fn has_paste_slot(&self, id: u64) -> bool {
    self
      .entries
      .iter()
      .any(|input| matches!(input, PendingInput::PasteSlot(slot) if *slot == id))
  }

  fn remove_paste_slot(&mut self, id: u64) -> bool {
    let Some(position) = self
      .entries
      .iter()
      .position(|input| matches!(input, PendingInput::PasteSlot(slot) if *slot == id))
    else {
      return false;
    };
    self.entries.remove(position);
    true
  }
}

fn enqueue_input(pending: &mut PendingInputQueue, input: PendingInput) -> bool {
  let kind = input.kind();
  let accepted = pending.push(input);
  if !accepted {
    log::warn!(
      target: "zhimaterm_app",
      "terminal.input_queue_full kind={kind} queued={} limit={}",
      pending.len(),
      pending.limit
    );
  }
  accepted
}

fn reliable_mouse_action(action: MouseAction) -> bool {
  matches!(action, MouseAction::Press { .. } | MouseAction::Release(_))
}

/// 队列空时先直发，满则按 FIFO 保留；这保证同一个输入只有一条送达路径。
fn submit_input_to(
  pending: &mut PendingInputQueue,
  input: PendingInput,
  send: impl FnOnce(&PendingInput) -> Result<(), CommandError>,
) -> bool {
  if pending.is_closed() {
    log::debug!(
      target: "zhimaterm_app",
      "terminal.input_rejected kind={} reason=closed",
      input.kind()
    );
    return false;
  }
  if !pending.is_empty() {
    return enqueue_input(pending, input);
  }
  match send(&input) {
    Ok(()) => true,
    Err(CommandError::QueueFull) => enqueue_input(pending, input),
    Err(CommandError::Closed) => {
      pending.close();
      log::debug!(
        target: "zhimaterm_app",
        "terminal.input_rejected kind={} reason=closed",
        input.kind()
      );
      false
    }
  }
}

/// 焦点边沿只有在直发成功或进入 pending 后才算已发；命令队列与 pending
/// 同时满时保留旧值，否则同值重试会被去重逻辑吞掉，程序端会永久停在错误的
/// focus 状态。
fn report_focus_edge(
  pending: &mut PendingInputQueue,
  focus_report: &Cell<Option<bool>>,
  focused: bool,
  send: impl FnOnce(&PendingInput) -> Result<(), CommandError>,
) -> bool {
  if focus_report.get() == Some(focused) {
    return true;
  }
  let accepted = submit_input_to(pending, PendingInput::Focus(focused), send);
  if accepted {
    focus_report.set(Some(focused));
  }
  accepted
}

fn begin_paste_slot(pending: &mut PendingInputQueue, next: &Cell<u64>) -> Option<u64> {
  let id = next.get().wrapping_add(1).max(1);
  next.set(id);
  if !pending.push(PendingInput::PasteSlot(id)) {
    log::warn!(
      target: "zhimaterm_app",
      "terminal.paste_slot_rejected queued={} limit={}",
      pending.len(),
      pending.limit
    );
    return None;
  }
  Some(id)
}

fn complete_paste_slot(
  pending: &mut PendingInputQueue,
  results: &mut HashMap<u64, String>,
  id: u64,
  text: Option<String>,
) -> bool {
  let Some(text) = text.filter(|text| !text.is_empty()) else {
    // 空剪贴板没有可投递内容：移除占位，后面的输入立即恢复流动。
    results.remove(&id);
    return pending.remove_paste_slot(id);
  };
  if !pending.has_paste_slot(id) {
    return false;
  }
  results.insert(id, text);
  true
}

/// 只从队首投递；QueueFull 保留队首等待下一帧，Closed 清空并停止。
/// 粘贴占位只有拿到结果后才在原位变成 Paste，未完成时整条队列阻塞。
/// 返回 true 表示队列已空或已关闭，false 表示仍需重试。
fn drain_pending_inputs(
  queue: &mut PendingInputQueue,
  paste_results: &mut HashMap<u64, String>,
  mut send: impl FnMut(&PendingInput) -> Result<(), CommandError>,
) -> bool {
  loop {
    let Some(input) = queue.front().cloned() else {
      return true;
    };
    let input = match input {
      PendingInput::PasteSlot(id) => {
        let Some(text) = paste_results.remove(&id) else {
          return false;
        };
        if text.is_empty() {
          queue.pop_front();
          continue;
        }
        let Some(front) = queue.front_mut() else {
          return true;
        };
        *front = PendingInput::Paste(text);
        continue;
      }
      input => input,
    };
    match send(&input) {
      Ok(()) => {
        queue.pop_front();
      }
      Err(CommandError::QueueFull) => return false,
      Err(CommandError::Closed) => {
        queue.close();
        paste_results.clear();
        return true;
      }
    }
  }
}

/// 一个会话格的界面句柄与只读状态。
/// 历史容量截断：推入一个样本并把超出容量的旧样本从队首挤掉。
pub struct SessionEntry {
  pub id: usize,
  pub kind: SessionKind,
  /// 建会话用的目标模板：分屏沿用同一本地 shell/cwd 来源。
  pub target: SessionTarget,
  pub source: String,
  pub session: Session,
  pub snapshot: Rc<RefCell<Option<TerminalSnapshot>>>,
  pub revision: Signal<u64>,
  pub title: Signal<String>,
  /// 前台程序响过铃且用户还没看过（看过即清）：侧栏行首的铃图标。
  pub bell_pending: Signal<bool>,
  /// 非活动标签收到通知且用户还没看过：侧栏会话行的通知图标（UX-33）。
  pub notification_pending: Signal<bool>,
  /// 用户设置的显示名；OSC 标题不会覆盖它。
  pub display_name: Signal<Option<String>>,
  /// 前台程序通过 OSC 0/2 设置的标题。
  pub osc_title: Signal<Option<String>>,
  pub status: Signal<SessionStatus>,
  pub exit_reason: Signal<Option<ExitReason>>,
  pub cwd: Signal<Option<PathBuf>>,
  /// 本地 shell 的前台进程探针：关闭确认要在点击时实时问它。
  pub foreground: RefCell<Option<Rc<zhimaterm_local::pty::ForegroundProbe>>>,
  pub probe: RefCell<Option<Rc<ProbeHandle>>>,
  pub probe_rows: Signal<Vec<ProcessRow>>,
  pub probe_ports: Signal<Vec<PortRow>>,
  pub probe_ports_error: Signal<Option<String>>,
  pub probe_error: Signal<Option<String>>,
  probe_generation: Rc<Cell<u64>>,
  /// 当前是否有采样流在跑；与 generation 分开，停止不把代际清零。
  probe_active: Rc<Cell<bool>>,
  pub agent_offer: Signal<Option<zhimaterm_session::agent::AgentSessionRecord>>,
  pub search_result: Signal<Option<SearchOutcome>>,
  pub progress: Signal<Option<zhimaterm_session::ProgressState>>,
  /// worker 上报的 OSC 22 指针形状；视图映射成 nsh 光标样式（CORE-26）。
  pub pointer_shape: Signal<PointerShape>,
  pub command_marks: Signal<Vec<zhimaterm_session::CommandMark>>,
  /// worker 最后一次悬停回报，连同产生它的格坐标一起保存。视图按当前
  /// hover cell 校验后才使用；保留最后值作为同格重入的记忆，离场不丢。
  pub hovered_link: Signal<Option<zhimaterm_session::HoveredLink>>,
  /// 本格临时字号：None = 跟随设置；不进工作区、不因设置保存而落盘。
  pub font_size_override: Signal<Option<f32>>,
  /// 已投递但尚未成功的尺寸：队列满时保留最新值，帧效应与短定时重试。
  pending_resize: Cell<Option<(usize, usize, u16, u16)>>,
  /// resize 重试代数：失败时递增，驱动终端格的立即重试效应。
  resize_retry: Signal<u64>,
  /// 已排一个短定时重试，避免每个帧效应重复挂表。
  resize_retry_scheduled: Cell<bool>,
  /// 最后一次上报的几何：重复 resize 不再发；格像素进键，换字体也要重报。
  last_size: Cell<(usize, usize, u16, u16)>,
  /// worker 队列满时按用户操作顺序保留的输入；非空期间新输入不再插队直发。
  pending_input: RefCell<PendingInputQueue>,
  /// 输入重试代数：QueueFull 后递增，驱动终端格的下一帧重试效应。
  input_retry: Signal<u64>,
  /// 已排一次下一帧重试，避免每个帧效应重复排表。
  input_retry_scheduled: Cell<bool>,
  /// 最后一次焦点上报值：切格/切标签/窗口失焦只发一次边沿。
  focus_report: Cell<Option<bool>>,
  /// 粘贴占位序号：只增不减，避免旧异步结果撞上新占位。
  paste_next: Cell<u64>,
  /// 已返回但尚未投递的粘贴文本，按占位 id 与队列中的 PasteSlot 关联。
  paste_results: RefCell<HashMap<u64, String>>,
}

impl PartialEq for SessionEntry {
  fn eq(&self, other: &Self) -> bool {
    self.id == other.id
  }
}

impl SessionEntry {
  pub fn write(&self, data: &str) -> bool {
    self.submit_input(PendingInput::Text(data.to_owned()))
  }

  pub fn key(&self, key: KeyInput) -> bool {
    self.submit_input(PendingInput::Key(key))
  }

  /// 复制与按键、粘贴同队列：队列满时保留到下一帧重试，不能像高频鼠标
  /// 事件那样直接丢弃。
  pub fn copy_selection(&self) -> bool {
    self.submit_input(PendingInput::Copy)
  }

  /// press/release 必须可靠；motion/wheel 是高频可丢事件，始终直发而不占
  /// pending 位置，队列满时直接丢弃并记 debug，避免把 release 挤在后面。
  pub fn mouse(&self, gesture: MouseGesture) -> bool {
    if reliable_mouse_action(gesture.action) {
      return self.submit_input(PendingInput::Mouse(gesture));
    }
    {
      let pending = self.pending_input.borrow();
      if pending.is_closed() {
        return false;
      }
      // 按下/释放已排队时，高频 motion 直发会越过它们到达 worker，导致
      // 先收到移动、后收到按下。这里宁可丢一拍移动；释放会携带最终格。
      if !pending.is_empty() {
        log::debug!(
          target: "zhimaterm_app",
          "terminal.mouse_dropped action={:?} reason=pending_before_press",
          gesture.action
        );
        return false;
      }
    }
    match self.session.mouse(gesture) {
      Ok(()) => true,
      Err(CommandError::QueueFull) => {
        log::debug!(
          target: "zhimaterm_app",
          "terminal.mouse_dropped action={:?} reason=queue_full",
          gesture.action
        );
        false
      }
      Err(CommandError::Closed) => {
        self.pending_input.borrow_mut().close();
        self.paste_results.borrow_mut().clear();
        false
      }
    }
  }

  /// 拖选延伸是高频、可丢的指针采样；press 还在 pending 时直发会越过它，
  /// 让 worker 先收到延伸而没有锚点。等队列腾空后的下一拍再送。
  pub fn drag_selection(&self, column: usize, row: usize, side: CellSide, overshoot: Option<VerticalOvershoot>) {
    {
      let pending = self.pending_input.borrow();
      if pending.is_closed() || !pending.is_empty() {
        return;
      }
    }
    self.session.drag_selection(column, row, side, overshoot);
  }

  fn submit_input(&self, input: PendingInput) -> bool {
    let mut pending = self.pending_input.borrow_mut();
    let accepted = submit_input_to(&mut pending, input, |input| self.send_input(input));
    let queued = accepted && !pending.is_empty();
    let closed = pending.is_closed();
    drop(pending);
    if closed {
      self.paste_results.borrow_mut().clear();
    }
    if queued {
      self.wake_input_retry();
    }
    accepted
  }

  fn send_input(&self, input: &PendingInput) -> Result<(), CommandError> {
    match input {
      PendingInput::Text(text) => self.session.input(text.clone()),
      PendingInput::Key(key) => self.session.key(key.clone()),
      PendingInput::Paste(text) => self.session.paste(text.clone()),
      PendingInput::Focus(focused) => self.session.focus(*focused),
      PendingInput::Mouse(gesture) => self.session.mouse(*gesture),
      PendingInput::Copy => self.session.copy_selection(),
      PendingInput::PasteSlot(_) => unreachable!("paste slot 必须先由 flush 解析成 Paste"),
    }
  }

  /// 尝试按 FIFO 排空 pending 输入；返回是否已经没有待投递输入。
  pub fn flush_pending_input(&self) -> bool {
    let mut pending = self.pending_input.borrow_mut();
    let mut results = self.paste_results.borrow_mut();
    drain_pending_inputs(&mut pending, &mut results, |input| self.send_input(input))
  }

  /// 快捷键命中时先占一个顺序位置；剪贴板异步读取期间后续输入都排在它后面。
  pub fn begin_paste(&self) -> Option<u64> {
    let mut pending = self.pending_input.borrow_mut();
    begin_paste_slot(&mut pending, &self.paste_next)
  }

  /// 用占位 id 回填剪贴板结果；空文本或拒绝时移除占位，恢复后续输入流动。
  pub fn complete_paste(&self, id: u64, text: Option<String>) {
    let accepted = {
      let mut pending = self.pending_input.borrow_mut();
      let mut results = self.paste_results.borrow_mut();
      complete_paste_slot(&mut pending, &mut results, id, text)
    };
    if accepted {
      self.wake_input_retry();
    }
  }

  pub fn input_retry(&self) -> u64 {
    self.input_retry.get()
  }

  pub fn input_retry_scheduled(&self) -> bool {
    self.input_retry_scheduled.get()
  }

  pub fn set_input_retry_scheduled(&self, scheduled: bool) {
    self.input_retry_scheduled.set(scheduled);
  }

  pub fn wake_input_retry(&self) {
    self.input_retry.update(|generation| *generation += 1);
  }

  /// 焦点上报只在边沿变化时发给 worker；worker 按 FOCUS_IN_OUT 决定是否写字节。
  pub fn report_focus(&self, focused: bool) {
    if self.focus_report.get() == Some(focused) {
      return;
    }
    let mut pending = self.pending_input.borrow_mut();
    let accepted = report_focus_edge(&mut pending, &self.focus_report, focused, |input| {
      self.send_input(input)
    });
    let queued = accepted && !pending.is_empty();
    // pending 已满而边沿被拒时也要把重试排上；终端效应的 flush 先腾出一格，
    // 下一拍 focus 效应才有机会重新报送；Closed 是终态，不再空转。
    let retry_rejected = !accepted && !pending.is_closed();
    drop(pending);
    if queued || retry_rejected {
      self.wake_input_retry();
    }
  }

  /// 「看过即清」：激活标签或点击本格即清响铃标记。
  pub fn clear_bell(&self) {
    self.bell_pending.set(false);
  }

  /// 通知标记与响铃同口径：切到该标签或点进该格即视为看过。
  pub fn clear_notification(&self) {
    self.notification_pending.set(false);
  }

  /// 相对文件链接的解析目录：优先 worker 上报的当前 cwd，尚无上报时用
  /// 会话启动目录；WSL 的 Linux 路径不参与宿主侧打开。
  pub fn link_directory(&self) -> Option<PathBuf> {
    self.cwd.get().or_else(|| match &self.kind {
      SessionKind::Local { cwd, .. } => cwd.clone(),
      _ => None,
    })
  }

  pub fn resize(&self, columns: usize, rows: usize, cell_width: u16, cell_height: u16) {
    // 模型最低两列；nsh 只保证 1 列，边界在适配层抬到模型契约。
    let columns = columns.max(2);
    let rows = rows.max(1);
    let size = (columns, rows, cell_width, cell_height);
    if size == self.last_size.get() {
      self.pending_resize.set(None);
      return;
    }
    self.pending_resize.set(Some(size));
    // 投递成功才记账；失败保留 pending，由视图的帧效应/短定时继续重试。
    match self.session.resize(columns, rows, cell_width, cell_height) {
      Ok(()) => {
        self.last_size.set(size);
        self.pending_resize.set(None);
      }
      Err(zhimaterm_session::CommandError::Closed) => self.pending_resize.set(None),
      Err(zhimaterm_session::CommandError::QueueFull) => self.wake_resize_retry(),
    }
  }

  /// 尝试把当前 pending 尺寸投递给 worker。返回是否已经没有待投递尺寸。
  pub fn flush_pending_resize(&self) -> bool {
    let Some(size) = self.pending_resize.get() else {
      return true;
    };
    if size == self.last_size.get() {
      self.pending_resize.set(None);
      return true;
    }
    match self.session.resize(size.0, size.1, size.2, size.3) {
      Ok(()) => {
        self.last_size.set(size);
        self.pending_resize.set(None);
        true
      }
      Err(zhimaterm_session::CommandError::Closed) => {
        self.pending_resize.set(None);
        true
      }
      Err(zhimaterm_session::CommandError::QueueFull) => false,
    }
  }

  pub fn resize_retry(&self) -> u64 {
    self.resize_retry.get()
  }

  pub fn resize_retry_scheduled(&self) -> bool {
    self.resize_retry_scheduled.get()
  }

  pub fn set_resize_retry_scheduled(&self, scheduled: bool) {
    self.resize_retry_scheduled.set(scheduled);
  }

  pub fn wake_resize_retry(&self) {
    self.resize_retry.update(|generation| *generation += 1);
  }

  pub fn close(&self) {
    self.session.close();
  }

  pub fn search(&self, pattern: &str, regex: bool, direction: SearchDirection) {
    let _ = self.session.search(pattern, regex, direction);
  }

  pub fn clear_search(&self) {
    self.session.clear_search();
  }

  /// 临时字号只改本格：每次按 1pt 步进，边界由终端字号契约夹取。
  pub fn zoom_font_size(&self, base: f32, delta: i8) {
    let current = self.font_size_override.get().unwrap_or(base);
    let next = step_font_size(current, delta);
    self.font_size_override.set(Some(next));
  }

  /// 复位回到跟随设置；之后设置字号变化时本格自然更新。
  pub fn reset_font_size(&self) {
    self.font_size_override.set(None);
  }

  pub fn apply_theme(&self, scheme: Arc<ColorScheme>) {
    self.session.set_theme(scheme);
  }

  pub fn apply_params(&self, option_as_alt: bool, history: usize) {
    self.session.set_params(zhimaterm_session::RuntimeParams {
      option_as_alt,
      scrolling_history: history,
    });
  }

  /// 运行面板展开时启动本地进程采样；幂等，重复调用只保留一个采样。
  pub fn start_probe(&self) {
    if self.probe_active.get() {
      return;
    }
    let Some(handle) = self.probe.borrow().as_ref().cloned() else {
      return;
    };
    let Some(generation) = begin_probe_stream(&self.probe_active, &self.probe_generation) else {
      return;
    };
    let events = handle.start();
    let rows = self.probe_rows;
    let ports = self.probe_ports;
    let ports_error = self.probe_ports_error;
    let error = self.probe_error;
    let generation_cell = self.probe_generation.clone();
    let active_cell = self.probe_active.clone();
    spawn(async move {
      while let Some(event) = events.recv().await {
        if !probe_stream_is_current(&active_cell, &generation_cell, generation) {
          continue;
        }
        match event {
          ProbeEvent::Sample(sample) => {
            let (next_rows, next_ports) = process_rows(&sample);
            rows.set(next_rows);
            ports.set(next_ports);
            ports_error.set(sample.ports_unavailable.clone());
            error.set(None);
          }
          ProbeEvent::Failed(message) => {
            rows.set(Vec::new());
            ports.set(Vec::new());
            ports_error.set(None);
            error.set(Some(message));
          }
        }
      }
      finish_probe_stream(&active_cell, &generation_cell, generation);
    });
  }

  pub fn stop_probe(&self) {
    if let Some(handle) = self.probe.borrow().as_ref() {
      handle.stop();
    }
    self.probe_active.set(false);
    self.probe_rows.set(Vec::new());
    self.probe_ports.set(Vec::new());
    self.probe_ports_error.set(None);
    self.probe_error.set(None);
  }

  pub fn kill_probe_process(&self, pid: u32, expect_exe: Option<&str>) -> Result<(), String> {
    let handle = self.probe.borrow().as_ref().cloned();
    let Some(handle) = handle else {
      return Err("本地进程探针未就绪".to_owned());
    };
    handle.kill(pid, expect_exe).map_err(|error| format!("{error:#}"))
  }
}

/// 一个标签：分屏树 + 格到会话的映射 + 用户名字。
pub struct Tab {
  pub id: usize,
  pub tree: RefCell<PaneTree>,
  pub entries: RefCell<HashMap<PaneId, Rc<SessionEntry>>>,
  pub name: Signal<Option<String>>,
}

impl Tab {
  pub fn focused_pane(&self) -> PaneId {
    self.tree.borrow().focused()
  }

  pub fn focused_entry(&self) -> Option<Rc<SessionEntry>> {
    let pane = self.focused_pane();
    self.entries.borrow().get(&pane).cloned()
  }

  pub fn entry(&self, pane: PaneId) -> Option<Rc<SessionEntry>> {
    self.entries.borrow().get(&pane).cloned()
  }

  pub fn title(&self) -> String {
    if let Some(name) = self.name.get() {
      return name;
    }
    let Some(entry) = self.focused_entry() else {
      return "—".to_owned();
    };
    if let Some(name) = entry.display_name.get() {
      return name;
    }
    if let Some(title) = entry.osc_title.get() {
      return title;
    }
    if let Some(cwd) = entry.cwd.get().or_else(|| match &entry.kind {
      SessionKind::Local { cwd, .. } => cwd.clone(),
      _ => None,
    }) {
      return sidebar_cwd(&cwd, zhimaterm_base::config_paths::home_dir().as_deref());
    }
    entry.title.get()
  }

  /// 任一格响过铃且未看过：侧栏行首的铃图标（ADR-074 §1、ADR-075 §2）。
  pub fn has_bell(&self) -> bool {
    self.entries.borrow().values().any(|entry| entry.bell_pending.get())
  }

  /// 任一格收到后台通知且未看过：侧栏行首的通知图标（UX-33）。
  pub fn has_notification(&self) -> bool {
    self
      .entries
      .borrow()
      .values()
      .any(|entry| entry.notification_pending.get())
  }

  /// 「切到这个标签就算看过」：激活标签清它全部格的响铃标记（旧界面基线）。
  pub fn clear_bells(&self) {
    for entry in self.entries.borrow().values() {
      entry.bell_pending.set(false);
    }
  }

  /// 切到这个标签就算看过通知：清掉全部格的侧栏通知标记（UX-33）。
  pub fn clear_notifications(&self) {
    for entry in self.entries.borrow().values() {
      entry.clear_notification();
    }
  }

  /// 会话行进度取任一格的第一条上报（分屏后台格也会显示，UX-36/37）。
  pub fn progress(&self) -> Option<ProgressState> {
    self.entries.borrow().values().find_map(|entry| entry.progress.get())
  }

  pub fn status(&self) -> SessionStatus {
    self
      .focused_entry()
      .map(|entry| entry.status.get())
      .unwrap_or(SessionStatus::Exited("已结束".into()))
  }

  /// 当前聚焦格的工作目录：新会话继承目录（ADR-054）。
  pub fn cwd(&self) -> Option<PathBuf> {
    self.focused_entry().and_then(|entry| {
      entry.cwd.get().or_else(|| match &entry.kind {
        SessionKind::Local { cwd, .. } => cwd.clone(),
        _ => None,
      })
    })
  }

  pub fn layout(&self) -> Option<crate::workspace::LayoutSpec> {
    self.tree.borrow().structure()
  }

  /// 关闭前是否需要确认：备用屏全屏程序或本地前台子进程。
  pub fn needs_confirmation(&self, pane: Option<PaneId>) -> bool {
    self.confirmation_entries(pane).iter().any(|entry| {
      let alt_screen = entry
        .snapshot
        .borrow()
        .as_ref()
        .is_some_and(|snapshot| snapshot.alt_screen);
      let foreground = entry.foreground.borrow().as_ref().is_some_and(|probe| probe.busy());
      alt_screen || foreground
    })
  }

  pub fn confirmation_sources(&self, pane: Option<PaneId>) -> Vec<String> {
    let mut sources: Vec<String> = self
      .confirmation_entries(pane)
      .iter()
      .filter_map(|entry| {
        let alt_screen = entry
          .snapshot
          .borrow()
          .as_ref()
          .is_some_and(|snapshot| snapshot.alt_screen);
        let foreground = entry.foreground.borrow().as_ref().is_some_and(|probe| probe.busy());
        if alt_screen {
          Some(format!("全屏程序 · {}", entry.source))
        } else if foreground {
          Some(format!("前台进程 · {}", entry.source))
        } else {
          None
        }
      })
      .collect();
    sources.sort();
    sources.dedup();
    sources
  }

  fn confirmation_entries(&self, pane: Option<PaneId>) -> Vec<Rc<SessionEntry>> {
    let entries = self.entries.borrow();
    match pane {
      Some(pane) => entries.get(&pane).cloned().into_iter().collect(),
      None => entries.values().cloned().collect(),
    }
  }
}

impl PartialEq for Tab {
  fn eq(&self, other: &Self) -> bool {
    self.id == other.id
  }
}

type TerminalRefs = Rc<RefCell<HashMap<(usize, PaneId), ComponentRef<Terminal>>>>;

/// 外壳全局状态。`Rc` 由根组件提供，视图通过 `use_context` 读取。
pub struct AppState {
  /// 会话/Tab 的 signal 必须在应用根 owner 下创建：从模态里打开的会话
  /// 不能随模态关闭被销毁（否则侧栏与终端 signal 立刻失效）。
  owner: Owner,
  pub tabs: Signal<Vec<Rc<Tab>>>,
  /// 活动标签 id。
  pub active: Signal<Option<usize>>,
  /// UI 当前聚焦键 `(tab_id, pane_id)`。分屏树是 RefCell，不能依赖其内部
  /// 字段触发 nsh 响应式；所有焦点写路径同时更新这个 signal。
  pub focus_key: Signal<Option<(usize, PaneId)>>,
  /// 程序化终端焦点转移的目标。转移期间忽略旧格迟到的 focus_in，等目标格
  /// 真正拿到键盘焦点后清除；用户点击不受影响。
  focus_transfer: Rc<Cell<Option<(usize, PaneId)>>>,
  /// 分屏拓扑/焦点变化（树本身不可响应式）。
  pub layout_rev: Signal<u64>,
  /// 左侧栏宽度（ADR-080）：只属于本次运行，不写入工作区。
  pub sidebar_width: Signal<f32>,
  /// 右侧运行面板开合与期望宽度（ADR-080）：不持久化。
  pub run_panel_open: Signal<bool>,
  pub run_panel_width: Signal<f32>,
  /// 键盘焦点是否在运行面板的进程/端口行或探针详情层：收起时只在这类焦点上归还终端。
  pub run_panel_focused: Signal<bool>,
  /// 侧栏搜索框持焦：收起面板后需要把它重新挂回键盘焦点。
  pub sidebar_filter_focused: Signal<bool>,
  /// 终端搜索框持焦：收起面板后同样要恢复，不能把焦点推给终端。
  pub terminal_search_focused: Signal<bool>,
  pub sidebar_filter_ref: RefCell<Option<ElementRef>>,
  pub search_input_ref: RefCell<Option<ElementRef>>,
  pub filter: Signal<String>,
  pub modal: Signal<Modal>,
  /// 打开右键菜单的会话 row；None = 没有菜单。按 row 记录，避免所有
  /// 会话行共享一个布尔而同时弹出。
  pub context_menu_tab: Signal<Option<usize>>,
  /// WSL 管理弹窗当前视图（见 [`WslView`]）。
  #[cfg(windows)]
  pub wsl_view: Signal<WslView>,
  /// WSL 安装镜像下拉展开时为真：Esc 先收下拉，与设置下拉同一让位口径。
  #[cfg(windows)]
  pub wsl_dropdown_open: Signal<bool>,
  /// WSL 标题行「WSL 操作」菜单展开时为真：Esc 先收菜单，不关模态。
  #[cfg(windows)]
  pub wsl_menu_open: Signal<bool>,
  pub search_open: Signal<bool>,
  pub search_query: Signal<String>,
  pub search_regex: Signal<bool>,
  pub toast: Signal<Option<String>>,
  pub settings: RefCell<settings::Store>,
  pub settings_error: Signal<Option<String>>,
  /// 设置页有下拉展开：全局 Esc/Enter 要让给下拉，不能直接关模态或提交。
  pub settings_dropdown_open: Signal<bool>,
  /// 下拉刚被「点外部」收起的时间：nsh 在按下时先收下拉，同一击的抬起
  /// 仍会到模态遮罩，不能让它把设置模态一起关掉（只吞这一击）。
  settings_press_outside_at: Cell<Option<Instant>>,
  /// 侧栏会话行拖拽排序的临时状态（手势结束即清空）。
  pub tab_drag: Signal<Option<TabDragState>>,
  /// 格焦点变化代数：终端格 focused 闭包与焦点 effect 的唯一订阅源。焦点
  /// 切换只 bump 它，不 bump `layout_rev`——分屏树不重建，nsh Terminal 的
  /// 虚拟列表不重排。
  pub focus_rev: Signal<u64>,
  /// 会话列表聚焦请求代数：⌘⇧E 后列表可能下一帧才挂载，根层 effect 按代数重试。
  pub session_list_focus_request: Signal<u64>,
  /// 会话列表容器是否持有键盘焦点（列表自身 on_focus/on_blur，非 focus-within）:
  /// 为真时终端格的自动对焦 effect 跳过，方向键切换会话焦点留在列表（ADR-061）。
  pub session_list_focused: Signal<bool>,
  /// 会话列表容器的元素句柄：⌘⇧E 聚焦列表用；列表重建时句柄随之更新。
  pub session_list_ref: RefCell<Option<ElementRef>>,
  /// 各格终端组件的句柄：键盘路径（Enter/Esc）把焦点交回聚焦格终端用。
  pub terminal_refs: TerminalRefs,
  pub workspace_error: Signal<Option<String>>,
  pub probe_selected: Signal<Option<ProcessRow>>,
  pub probe_kill_confirm: Signal<Option<(usize, u32, Option<String>)>>,
  pub probe_entry: Cell<Option<usize>>,
  /// 运行面板当前想要的 entry id（信号版，供 ProbeReady 到达时对账）。
  pub probe_wanted: Signal<Option<usize>>,
  pub font_size: Signal<f32>,
  pub font_family: Signal<Option<String>>,
  /// 终端网格的 OpenType 特性（ADR-059），CSS 串供 nsh 根样式继承。
  pub font_features: Signal<String>,
  /// 界面字体（None = 系统默认）：根视图显式设置，避免被 nsh 的 host token
  /// 覆盖。
  pub ui_font_family: Signal<Option<String>>,
  pub line_height: Signal<f32>,
  /// ⌥ 作为 Alt：终端按键接管表按它决定 macOS 的 Option 文本键归属。
  pub option_as_alt: Signal<bool>,
  pub created: Cell<usize>,
  pub next_entry: Cell<usize>,
  /// toast 代际：每个新 toast 取新 token，旧 timeout 不得清掉新 toast。
  pub toast_generation: Signal<u64>,
  /// 工作区落盘请求的代数：signal 驱动同帧合并（ADR-074 §8）。
  pub save_request: Signal<u64>,
}

impl AppState {
  /// 建状态并恢复工作区；必须在组件 owner 内调用（信号与后台任务的归属）。
  pub fn new() -> Rc<Self> {
    let owner = Owner::current();
    let (store, settings_error) = settings::Store::load();
    let settings = store.settings().cloned().unwrap_or_default();
    crate::trace::set_enabled(settings.trace_log_or_default());
    crate::ui_theme::apply_from_settings(&settings);
    zhimaterm_ui::scale::set_ui_font_size(settings.ui_font_size_or_default());
    if let Err(error) = AgentHookStore::set_enabled(settings.restore_agent_sessions_or_default()) {
      log::warn!(target: "zhimaterm_app", "agent_hook.gate_failed error={error:#}");
    }
    let font_size = settings.font_size_or_default();
    let font_family = settings.font_family.clone();
    let font_features = settings.effective_font_features();
    let ui_font_family = settings.ui_font_family.clone();
    let state = Rc::new(Self {
      owner,
      tabs: signal(Vec::new()),
      active: signal(None),
      focus_key: signal(None),
      focus_transfer: Rc::new(Cell::new(None)),
      layout_rev: signal(0),
      sidebar_width: signal(DEFAULT_SIDEBAR_WIDTH),
      run_panel_open: signal(true),
      run_panel_width: signal(DEFAULT_RUN_PANEL_WIDTH),
      run_panel_focused: signal(false),
      sidebar_filter_focused: signal(false),
      terminal_search_focused: signal(false),
      sidebar_filter_ref: RefCell::new(None),
      search_input_ref: RefCell::new(None),
      filter: signal(String::new()),
      modal: signal(Modal::None),
      context_menu_tab: signal(None),
      #[cfg(windows)]
      wsl_view: signal(WslView::List),
      #[cfg(windows)]
      wsl_dropdown_open: signal(false),
      #[cfg(windows)]
      wsl_menu_open: signal(false),
      search_open: signal(false),
      search_query: signal(String::new()),
      search_regex: signal(false),
      toast: signal(None),
      settings: RefCell::new(store),
      settings_error: signal(settings_error),
      settings_dropdown_open: signal(false),
      settings_press_outside_at: Cell::new(None),
      tab_drag: signal(None),
      focus_rev: signal(0),
      session_list_focus_request: signal(0),
      session_list_focused: signal(false),
      session_list_ref: RefCell::new(None),
      terminal_refs: Rc::new(RefCell::new(HashMap::new())),
      workspace_error: signal(None),
      probe_selected: signal(None),
      probe_kill_confirm: signal(None),
      probe_entry: Cell::new(None),
      probe_wanted: signal(None),
      font_size: signal(font_size),
      font_family: signal(font_family),
      font_features: signal(font_features),
      ui_font_family: signal(ui_font_family),
      line_height: signal(font::line_height(font_size)),
      option_as_alt: signal(settings.option_as_alt),
      created: Cell::new(0),
      next_entry: Cell::new(1),
      toast_generation: signal(0u64),
      save_request: signal(0),
    });
    state.push_theme_and_params();
    state.restore_workspace();
    // 同帧合并落盘：多次请求在同一提交里只写一次；初始代数 0 不落盘
    // （恢复路径刚读过盘，启动无需回写）。
    let save_state = state.clone();
    let saved_generation = Cell::new(0u64);
    effect(move || {
      let generation = save_state.save_request.get();
      if generation == saved_generation.get() {
        return;
      }
      saved_generation.set(generation);
      save_state.save_workspace();
    });
    // ⌘⇧E 的会话列表聚焦：同一条「请求代数 + effect 重试」路径（三条焦点
    // 路径统一，ADR-074 §2）。
    let list_focus_state = state.clone();
    let list_focused_generation = Cell::new(0u64);
    effect(move || {
      let generation = list_focus_state.session_list_focus_request.get();
      if generation == list_focused_generation.get() {
        return;
      }
      list_focused_generation.set(generation);
      let list = *list_focus_state.session_list_ref.borrow();
      if let Some(list) = list {
        list.focus();
        return;
      }
      let retry_state = list_focus_state.clone();
      spawn(async move {
        for _ in 0..5 {
          next_frame().await;
          let list = *retry_state.session_list_ref.borrow();
          if let Some(list) = list {
            list.focus();
            break;
          }
        }
      });
    });
    state
  }

  pub fn settings_snapshot(&self) -> Settings {
    self.settings.borrow().settings().cloned().unwrap_or_default()
  }

  // --- 标签与会话 ---------------------------------------------------------

  pub fn active_tab(&self) -> Option<Rc<Tab>> {
    let id = self.active.get()?;
    self.tabs.get().into_iter().find(|tab| tab.id == id)
  }

  pub fn active_entry(&self) -> Option<Rc<SessionEntry>> {
    self.active_tab().and_then(|tab| tab.focused_entry())
  }

  pub fn entry_by_id(&self, id: usize) -> Option<Rc<SessionEntry>> {
    self
      .tabs
      .get()
      .into_iter()
      .flat_map(|tab| tab.entries.borrow().values().cloned().collect::<Vec<_>>())
      .find(|entry| entry.id == id)
  }

  pub fn window_title(&self) -> String {
    let _ = self.layout_rev.get();
    let _ = self.active.get();
    self
      .active_tab()
      .map(|tab| format!("{} — ZhimaTerm", tab.title()))
      .unwrap_or_else(|| "ZhimaTerm".to_owned())
  }

  /// 统一浮层 guard：右键菜单与模态挡住全部应用快捷键。探针详情是运行面板
  /// 的子层，只有它持焦时才允许 Ctrl+/ 收起面板（其余模态仍优先）。
  pub fn action_available(&self, action: AppAction) -> bool {
    if self.context_menu_tab.get().is_some() {
      return false;
    }
    match self.modal.get() {
      Modal::None => true,
      Modal::ProcessDetail(_) => action == AppAction::ToggleRunPanel && self.run_panel_focused.get(),
      _ => false,
    }
  }

  pub fn close_context_menu(&self) {
    self.context_menu_tab.set(None);
  }

  /// 当前会话的终端搜索：模式为空时清掉高亮。
  pub fn run_search(&self, direction: SearchDirection) {
    let _span = crate::trace::span!("run_search", direction);
    let Some(entry) = self.active_entry() else {
      return;
    };
    let pattern = self.search_query.get();
    if pattern.is_empty() {
      entry.clear_search();
      return;
    }
    entry.search(&pattern, self.search_regex.get(), direction);
  }

  /// 关闭当前模态，Esc 在 WSL 子层与进程详情里按层级退出。
  pub fn cancel_modal(&self) {
    // 下拉展开时 Esc 先收下拉（nsh 弹层自己处理）；模态保持。
    if self.settings_dropdown_open.get() {
      return;
    }
    match self.modal.get() {
      // WSL 子层（新增安装/分发版设置）同理退一层；镜像下拉展开时先收下拉
      #[cfg(windows)]
      Modal::WslManager => {
        if self.wsl_dropdown_open.get() || self.wsl_menu_open.get() {
          return;
        }
        if self.wsl_view.get() != WslView::List {
          self.wsl_view.set(WslView::List);
          return;
        }
      }
      Modal::ProcessDetail(_) => self.close_process_detail(),
      _ => {}
    }
    self.modal.set(Modal::None);
  }

  pub fn close_search(&self) {
    crate::trace::event!("close_search");
    self.search_open.set(false);
    self.terminal_search_focused.set(false);
    self.search_query.set(String::new());
    if let Some(entry) = self.active_entry() {
      entry.clear_search();
    }
  }

  pub fn visible_tabs(&self) -> Vec<Rc<Tab>> {
    let filter = self.filter.get().trim().to_lowercase();
    self
      .tabs
      .get()
      .into_iter()
      .filter(|tab| filter.is_empty() || tab.title().to_lowercase().contains(&filter))
      .collect()
  }

  pub fn activate(&self, id: usize) {
    let _span = crate::trace::span!("activate", id);
    if self.tabs.get().iter().any(|tab| tab.id == id) {
      self.active.set(Some(id));
      if let Some(tab) = self.active_tab() {
        self.arm_focus_transfer(id, tab.focused_pane());
        self.focus_key.set(Some((id, tab.focused_pane())));
      }
      // 切到这个标签就算看过：清掉它全部格的响铃标记（旧界面基线）。
      if let Some(tab) = self.active_tab() {
        tab.clear_bells();
        tab.clear_notifications();
      }
      self.layout_rev.update(|rev| *rev += 1);
      if self.search_open.get() {
        self.run_search(SearchDirection::Forward);
      }
      self.refresh_probe();
      self.request_save_workspace();
    }
  }

  /// ⌘⇧E：把焦点交给常驻会话列表（ADR-061 §1）。列表下一帧才挂载时，
  /// 按请求代数走根层 effect 重试。
  pub fn focus_session_list(&self) {
    crate::trace::event!("focus_session_list");
    self.run_panel_focused.set(false);
    self.sidebar_filter_focused.set(false);
    self.terminal_search_focused.set(false);
    self.session_list_focus_request.update(|generation| *generation += 1);
  }

  /// 把键盘焦点交给聚焦格的终端：首帧 API 未注册时按帧重查注册表；
  /// 连续两帧确认以覆盖 nsh dialog 关闭时的自动焦点恢复。
  pub fn focus_active_terminal(&self) {
    let refs = self.terminal_refs.clone();
    let focus_key = self.focus_key;
    let Some(target) = focus_key.get() else {
      return;
    };
    spawn(async move {
      // nsh dialog 关闭后会把焦点还给打开前的目标；只复焦一次会输给它的
      // 自动恢复。连续两帧各确认一次，让终端成为最终的焦点所有者。
      for _ in 0..2 {
        next_frame().await;
        if focus_key.get() != Some(target) {
          break;
        }
        let (tab, pane) = target;
        let Some(term) = refs.borrow().get(&(tab, pane)).cloned() else {
          continue;
        };
        if let Some(api) = term.api::<TerminalApi>() {
          api.focus();
        }
      }
    });
  }

  pub fn register_terminal(&self, tab: usize, pane: PaneId, term: ComponentRef<Terminal>) {
    self.terminal_refs.borrow_mut().insert((tab, pane), term);
  }

  pub fn unregister_terminal(&self, tab: usize, pane: PaneId) {
    self.terminal_refs.borrow_mut().remove(&(tab, pane));
  }

  pub fn toggle_run_panel(&self) {
    let _span = crate::trace::span!("toggle_run_panel");
    self.run_panel_open.update(|open| *open = !*open);
    if !self.run_panel_open.get() {
      let focus = self.panel_close_focus();
      self.close_process_detail();
      self.run_panel_focused.set(false);
      self.restore_panel_close_focus(focus);
    }
    self.refresh_probe();
  }

  fn panel_close_focus(&self) -> PanelCloseFocus {
    if self.run_panel_focused.get() {
      PanelCloseFocus::Terminal
    } else if self.terminal_search_focused.get() {
      PanelCloseFocus::TerminalSearch
    } else if self.sidebar_filter_focused.get() {
      PanelCloseFocus::SidebarFilter
    } else if self.session_list_focused.get() {
      PanelCloseFocus::SessionList
    } else {
      PanelCloseFocus::None
    }
  }

  fn restore_panel_close_focus(&self, focus: PanelCloseFocus) {
    if focus == PanelCloseFocus::Terminal {
      self.focus_active_terminal();
      return;
    }
    let element = match focus {
      PanelCloseFocus::TerminalSearch => *self.search_input_ref.borrow(),
      PanelCloseFocus::SidebarFilter => *self.sidebar_filter_ref.borrow(),
      PanelCloseFocus::SessionList => *self.session_list_ref.borrow(),
      PanelCloseFocus::Terminal | PanelCloseFocus::None => None,
    };
    let Some(element) = element else {
      return;
    };
    // 面板关闭时这些控件仍在树上：当场排队 focus，避免下一帧前的焦点空窗。
    element.focus();
    spawn(async move {
      next_frame().await;
      element.focus();
    });
  }

  /// 运行面板的采样只跟着「面板展开 + 活动标签的聚焦格」走：切走即停，
  /// 切回来重开（ADR-080 §3）。
  fn refresh_probe(&self) {
    let focused = self.active_entry();
    let wanted_id = run_probe_target(self.run_panel_open.get(), focused.as_ref().map(|entry| entry.id));
    let wanted = focused.filter(|entry| wanted_id == Some(entry.id));
    let previous = self.probe_entry.get();
    if previous != wanted_id {
      if let Some(id) = previous
        && let Some(entry) = self.entry_by_id(id)
      {
        entry.stop_probe();
      }
      self.probe_entry.set(wanted_id);
      self.probe_wanted.set(wanted_id);
      // 采样目标换了，详情里的行与结束确认都已失效；模态若开着随之关闭。
      self.close_process_detail();
    }
    if let Some(entry) = wanted {
      entry.start_probe();
    }
  }

  pub fn cycle(&self, delta: isize) {
    let tabs = self.tabs.get();
    if tabs.is_empty() {
      return;
    }
    let current = self
      .active
      .get()
      .and_then(|id| tabs.iter().position(|tab| tab.id == id))
      .unwrap_or(0) as isize;
    let next = (current + delta).rem_euclid(tabs.len() as isize) as usize;
    let next_id = tabs[next].id;
    tabs[next].clear_bells();
    tabs[next].clear_notifications();
    self.active.set(Some(next_id));
    self.focus_key.set(Some((next_id, tabs[next].focused_pane())));
    self.layout_rev.update(|rev| *rev += 1);
    if self.search_open.get() {
      self.run_search(SearchDirection::Forward);
    }
    self.refresh_probe();
    self.request_save_workspace();
  }

  pub fn open_local(&self) {
    let cwd = self.active_tab().and_then(|tab| tab.cwd());
    self.open_local_at(cwd);
  }

  pub fn open_local_at(&self, cwd: Option<PathBuf>) {
    crate::trace::event!("open_local");
    let settings = self.settings_snapshot();
    let cwd = cwd.or_else(|| settings.local_workdir_or_default().map(PathBuf::from));
    let shell = settings
      .local_shell_or_default()
      .map(PathBuf::from)
      .filter(|path| path.is_absolute())
      .map(|program| LocalShell::Program {
        program,
        cwd: cwd.clone(),
      })
      .unwrap_or(LocalShell::Default { cwd: cwd.clone() });
    let target = SessionTarget::Local { shell };
    let entry = self.start_session(
      target,
      SessionKind::Local {
        number: self.created.get() + 1,
        cwd: cwd.clone(),
      },
    );
    self.push_tab(entry);
  }

  #[cfg(windows)]
  pub fn open_wsl(&self, distro: String) {
    let target = SessionTarget::Local {
      shell: LocalShell::Wsl { distro: distro.clone() },
    };
    let number = self.created.get() + 1;
    let entry = self.start_session(target, SessionKind::Wsl { distro, number });
    self.push_tab(entry);
  }

  fn push_tab(&self, entry: Rc<SessionEntry>) {
    let id = self.next_entry.get();
    self.next_entry.set(id + 1);
    let tree = PaneTree::new(1);
    let tab = self.owner.run(|| {
      Rc::new(Tab {
        id,
        tree: RefCell::new(tree),
        entries: RefCell::new(HashMap::from([(1, entry)])),
        name: signal(None),
      })
    });
    self.tabs.update(|tabs| tabs.push(tab));
    self.active.set(Some(id));
    self.arm_focus_transfer(id, 1);
    self.focus_key.set(Some((id, 1)));
    self.layout_rev.update(|rev| *rev += 1);
    self.request_save_workspace();
    self.refresh_probe();
  }

  pub fn close_tab(&self, id: usize) {
    let _span = crate::trace::span!("close_tab", tab = id);
    let tab = self.tabs.get().into_iter().find(|tab| tab.id == id);
    let inherited_cwd = tab.as_ref().and_then(|tab| {
      tab.entries.borrow().values().find_map(|entry| {
        entry.cwd.get().or_else(|| match &entry.kind {
          SessionKind::Local { cwd, .. } => cwd.clone(),
          _ => None,
        })
      })
    });
    if let Some(tab) = &tab {
      for entry in tab.entries.borrow().values() {
        entry.stop_probe();
        entry.close();
      }
    }
    let mut active_after = None;
    self.tabs.update(|tabs| {
      if let Some(index) = tabs.iter().position(|tab| tab.id == id) {
        tabs.remove(index);
        active_after = tabs
          .get(index.saturating_sub(1))
          .or_else(|| tabs.first())
          .map(|tab| tab.id);
      }
    });
    if self.active.get() == Some(id) {
      self.active.set(active_after);
      if let Some(next) = active_after
        && let Some(tab) = self.tabs.get().into_iter().find(|tab| tab.id == next)
      {
        self.arm_focus_transfer(next, tab.focused_pane());
        self.focus_key.set(Some((next, tab.focused_pane())));
        tab.clear_bells();
        tab.clear_notifications();
      }
    }
    if self.tabs.get().is_empty() {
      self.open_local_at(inherited_cwd);
    }
    self.layout_rev.update(|rev| *rev += 1);
    self.request_save_workspace();
    self.refresh_probe();
  }

  /// 关闭聚焦格；返回是否已把整个标签关掉。
  pub fn close_focused_pane(&self) -> bool {
    let Some(tab) = self.active_tab() else {
      return false;
    };
    self.close_pane(tab.id, tab.focused_pane())
  }

  /// 关闭指定标签里的指定格；最后一个格关掉时整个标签一起关。
  pub fn close_pane(&self, tab_id: usize, pane: PaneId) -> bool {
    let _span = crate::trace::span!("close_pane", tab = tab_id, pane);
    let Some(tab) = self.tabs.get().into_iter().find(|tab| tab.id == tab_id) else {
      return false;
    };
    let closed = tab.tree.borrow_mut().close(pane);
    if let Some(entry) = tab.entries.borrow_mut().remove(&pane) {
      entry.stop_probe();
      entry.close();
    }
    self.layout_rev.update(|rev| *rev += 1);
    // 关格可能把焦点挪到兄弟格（树内隐式移动），通知格焦点闭包。
    self.focus_rev.update(|rev| *rev += 1);
    if closed.is_none() {
      self.close_tab(tab.id);
      true
    } else {
      self.focus_key.set(Some((tab.id, tab.focused_pane())));
      self.request_save_workspace();
      self.refresh_probe();
      false
    }
  }

  pub fn focus_pane(&self, tab_id: usize, pane: PaneId) {
    crate::trace::event!("focus_pane", tab = tab_id, pane);
    self.arm_focus_transfer(tab_id, pane);
    self.apply_focus(tab_id, pane);
    self.focus_active_terminal();
  }

  /// 终端隐藏输入真正获得焦点时回到外壳同步。程序化转移尚未到达目标时，
  /// 旧格迟到的 focus_in 被忽略，避免把刚切到的新格抢回旧格。
  pub fn note_terminal_focus(&self, tab_id: usize, pane: PaneId) {
    let Some(target) = self.focus_transfer.get() else {
      return;
    };
    if target != (tab_id, pane) {
      return;
    }
    self.focus_transfer.set(None);
    self.apply_focus(tab_id, pane);
  }

  fn arm_focus_transfer(&self, tab_id: usize, pane: PaneId) {
    let target = (tab_id, pane);
    self.focus_transfer.set(Some(target));
    let transfer = self.focus_transfer.clone();
    set_timeout(Duration::from_secs(2), move || {
      if transfer.get() == Some(target) {
        transfer.set(None);
      }
    });
  }

  fn apply_focus(&self, tab_id: usize, pane: PaneId) {
    if let Some(tab) = self.tabs.get().into_iter().find(|tab| tab.id == tab_id) {
      if let Some(entry) = tab.entry(pane) {
        entry.clear_notification();
      }
      tab.tree.borrow_mut().focus(pane);
      self.focus_key.set(Some((tab_id, pane)));
      self.run_panel_focused.set(false);
      self.sidebar_filter_focused.set(false);
      self.terminal_search_focused.set(false);
      self.focus_rev.update(|rev| *rev += 1);
      if self.search_open.get() {
        self.run_search(SearchDirection::Forward);
      }
      self.refresh_probe();
    }
  }

  /// 键盘在分屏之间循环焦点；树序即左/上到右/下的阅读顺序。
  pub fn cycle_pane(&self, delta: isize) {
    let Some(tab) = self.active_tab() else {
      return;
    };
    let Some(pane) = tab.tree.borrow().next_focused(delta) else {
      return;
    };
    self.focus_pane(tab.id, pane);
  }

  pub fn zoom_focused_font(&self, delta: i8) {
    let base = self.font_size.get();
    if let Some(entry) = self.active_entry() {
      entry.zoom_font_size(base, delta);
    }
  }

  pub fn reset_focused_font(&self) {
    if let Some(entry) = self.active_entry() {
      entry.reset_font_size();
    }
  }

  pub fn jump_focused_mark(&self, direction: MarkDirection) {
    if let Some(entry) = self.active_entry()
      && let Err(error) = entry.session.jump_mark(direction)
    {
      log::warn!(target: "zhimaterm_app", "terminal.jump_mark_failed error={error}");
    }
  }

  pub fn split(&self, axis: SplitAxis) {
    let _span = crate::trace::span!("split", axis);
    let Some(tab) = self.active_tab() else {
      return;
    };
    let source_pane = tab.focused_pane();
    // 分屏源必须在 `split` 之前取：`PaneTree::split` 会把焦点移到新格，
    // 而新格这时还没有 SessionEntry。
    let Some(source_entry) = tab.focused_entry() else {
      return;
    };
    let cwd = source_entry.cwd.get().or_else(|| tab.cwd());
    let Some(new_pane) = tab.tree.borrow_mut().split(source_pane, axis) else {
      return;
    };
    self.arm_focus_transfer(tab.id, new_pane);
    self.focus_key.set(Some((tab.id, new_pane)));
    self.focus_active_terminal();
    let SessionTarget::Local { shell } = source_entry.target.clone();
    let target = SessionTarget::Local {
      shell: shell.with_cwd(cwd.clone()),
    };
    let kind = match &source_entry.kind {
      #[cfg(windows)]
      SessionKind::Wsl { distro, .. } => SessionKind::Wsl {
        distro: distro.clone(),
        number: self.created.get() + 1,
      },
      _ => SessionKind::Local {
        number: self.created.get() + 1,
        cwd: cwd.clone(),
      },
    };
    let entry = self.start_session(target, kind);
    tab.entries.borrow_mut().insert(new_pane, entry);
    self.layout_rev.update(|rev| *rev += 1);
    // `PaneTree::split` 已把焦点移到新格，通知格焦点闭包（结构变化由
    // layout_rev 重建承载）。
    self.focus_rev.update(|rev| *rev += 1);
    self.request_save_workspace();
    self.refresh_probe();
  }

  // --- 会话事件泵 ---------------------------------------------------------

  fn start_session(&self, target: SessionTarget, kind: SessionKind) -> Rc<SessionEntry> {
    self.start_session_numbered(target, kind, None)
  }

  fn start_session_numbered(
    &self,
    target: SessionTarget,
    kind: SessionKind,
    number: Option<usize>,
  ) -> Rc<SessionEntry> {
    self.owner.run(|| {
      let settings = self.settings_snapshot();
      let number = number.unwrap_or_else(|| {
        let number = self.created.get() + 1;
        self.created.set(number);
        number
      });
      self.created.set(self.created.get().max(number));
      let local = matches!(kind, SessionKind::Local { .. });
      let scrollback = if local && settings.restore_scrollback_or_default() {
        zhimaterm_session::file_for(number)
      } else {
        None
      };
      let agent_record = if local && settings.restore_agent_sessions_or_default() {
        zhimaterm_session::agent::record_file(number).ok()
      } else {
        None
      };
      let source = target.description();
      let target_template = target.clone();
      let config = SessionConfig {
        size: StartupSize::AwaitLayout { fallback: (80, 24) },
        target,
        number,
        backend: settings.terminal_backend_or_default(),
        history: settings.scrolling_history_or_default(),
        scrollback,
        agent_record,
        cwd_integration: settings.powershell_cwd_integration_or_default(),
      };
      let (session, events) = zhimaterm_session::spawn(config);
      let entry_id = self.next_entry.get();
      self.next_entry.set(entry_id + 1);
      let entry = Rc::new(SessionEntry {
        id: entry_id,
        kind,
        target: target_template,
        source: source.clone(),
        session,
        snapshot: Rc::new(RefCell::new(None)),
        revision: signal(0),
        title: signal(source.clone()),
        bell_pending: signal(false),
        notification_pending: signal(false),
        display_name: signal(None),
        osc_title: signal(None),
        status: signal(SessionStatus::Starting),
        exit_reason: signal(None),
        cwd: signal(None),
        foreground: RefCell::new(None),
        probe: RefCell::new(None),
        probe_rows: signal(Vec::new()),
        probe_ports: signal(Vec::new()),
        probe_ports_error: signal(None),
        probe_error: signal(None),
        probe_generation: Rc::new(Cell::new(0)),
        probe_active: Rc::new(Cell::new(false)),
        agent_offer: signal(None),
        search_result: signal(None),
        progress: signal(None),
        pointer_shape: signal(PointerShape::Text),
        command_marks: signal(Vec::new()),
        hovered_link: signal(None),
        font_size_override: signal(None),
        pending_resize: Cell::new(None),
        resize_retry: signal(0),
        resize_retry_scheduled: Cell::new(false),
        last_size: Cell::new((0, 0, 0, 0)),
        pending_input: RefCell::new(PendingInputQueue::new()),
        input_retry: signal(0),
        input_retry_scheduled: Cell::new(false),
        focus_report: Cell::new(Some(false)),
        paste_next: Cell::new(0),
        paste_results: RefCell::new(HashMap::new()),
      });
      entry.apply_theme(Arc::new(
        zhimaterm_base::theme::builtin(settings.theme.as_deref().unwrap_or("Default"))
          .unwrap_or_else(zhimaterm_base::theme::default_theme)
          .scheme,
      ));
      entry.apply_params(settings.option_as_alt, settings.scrolling_history_or_default());
      self.spawn_session_events(entry.clone(), events);
      entry
    })
  }

  fn spawn_session_events(&self, entry: Rc<SessionEntry>, events: SessionEvents) {
    let toast = self.toast;
    let toast_generation = self.toast_generation;
    let active = self.active;
    let tabs = self.tabs;
    let probe_run = self.run_panel_open;
    let probe_wanted = self.probe_wanted;
    let entry_id = entry.id;
    spawn(async move {
      while let Some(event) = events.recv().await {
        match event {
          SessionEvent::Frame(snapshot) => {
            *entry.snapshot.borrow_mut() = Some(snapshot);
            entry.revision.update(|rev| *rev += 1);
          }
          SessionEvent::Control(control) => match control {
            ControlEvent::Started => entry.status.set(SessionStatus::Running),
            ControlEvent::Title(title) => {
              entry.osc_title.set((!title.trim().is_empty()).then_some(title));
            }
            ControlEvent::ClipboardStore(text) => drop(set_clipboard_text(text)),
            ControlEvent::SelectionCopied(Some(text)) => drop(set_clipboard_text(text)),
            ControlEvent::SelectionCopied(None) => {}
            ControlEvent::Bell => entry.bell_pending.set(true),
            ControlEvent::ProbeReady(handle) => {
              *entry.probe.borrow_mut() = Some(Rc::new(handle));
              if probe_run.get() && probe_wanted.get() == Some(entry_id) {
                entry.start_probe();
              }
            }
            ControlEvent::SearchResult(result) => entry.search_result.set(Some(result)),
            ControlEvent::Notify { title, body } => {
              let in_active_tab = active.get().is_some_and(|id| {
                tabs
                  .get()
                  .into_iter()
                  .find(|tab| tab.id == id)
                  .is_some_and(|tab| tab.entries.borrow().values().any(|candidate| candidate.id == entry_id))
              });
              if in_active_tab {
                // 活动标签的通知走窗口级 toast；标题只随这一条内存文案走，
                // 不落会话状态、不进日志（UX-32/UX-34）。
                set_timed_toast(toast, toast_generation, notification_text(&title, &body));
              } else {
                // 后台标签只点亮侧栏标记，不抢焦点（UX-33）。
                entry.notification_pending.set(true);
              }
            }
            ControlEvent::Progress(ProgressState::Remove) => entry.progress.set(None),
            ControlEvent::Progress(state) => entry.progress.set(Some(state)),
            ControlEvent::CommandMarks(marks) => entry.command_marks.set(marks.to_vec()),
            ControlEvent::HoveredLink(report) => entry.hovered_link.set(Some(report)),
            ControlEvent::CwdChanged(cwd) => entry.cwd.set(Some(cwd)),
            ControlEvent::Exited(SessionExit { description, reason }) => {
              entry.status.set(SessionStatus::Exited(description));
              entry.exit_reason.set(Some(reason));
              entry.progress.set(None);
              entry.clear_notification();
            }
            ControlEvent::Failed(message) => {
              entry.status.set(SessionStatus::Failed(message.clone()));
              set_timed_toast(toast, toast_generation, message);
            }
            ControlEvent::ForegroundProbeReady(probe) => {
              *entry.foreground.borrow_mut() = Some(Rc::new(probe));
            }
            ControlEvent::AgentSession(record) => entry.agent_offer.set(record),
            ControlEvent::Pointer(shape) => entry.pointer_shape.set(shape),
          },
        }
      }
      if !entry.status.get().is_over() {
        entry.status.set(SessionStatus::Disconnected("连接已断开".into()));
      }
    });
  }

  // --- 设置与主题 ---------------------------------------------------------

  pub fn apply_settings(&self, edited: &SettingsValues) -> Result<(), String> {
    let _span = crate::trace::span!("apply_settings");
    let saved = self.settings.borrow_mut().apply(edited);
    let next = edited.to_settings(&self.settings_snapshot());
    self.font_size.set(edited.font_size);
    self.font_family.set(Some(edited.font_family.clone()));
    self.font_features.set(next.effective_font_features());
    self.ui_font_family.set(edited.ui_font_family.clone());
    self.line_height.set(font::line_height(edited.font_size));
    zhimaterm_ui::scale::set_ui_font_size(edited.ui_font_size);
    crate::trace::set_enabled(edited.trace_log);
    self.option_as_alt.set(edited.option_as_alt);
    crate::ui_theme::apply_with(
      next
        .theme
        .as_deref()
        .unwrap_or(zhimaterm_base::theme::DEFAULT_THEME_NAME),
      &next,
    );
    if let Err(error) = AgentHookStore::set_enabled(edited.restore_agent_sessions) {
      log::warn!(target: "zhimaterm_app", "agent_hook.gate_failed error={error:#}");
    }
    let scheme = Arc::new(
      zhimaterm_base::theme::builtin(
        next
          .theme
          .as_deref()
          .unwrap_or(zhimaterm_base::theme::DEFAULT_THEME_NAME),
      )
      .unwrap_or_else(zhimaterm_base::theme::default_theme)
      .scheme,
    );
    for tab in self.tabs.get() {
      for entry in tab.entries.borrow().values() {
        entry.apply_theme(scheme.clone());
        entry.apply_params(edited.option_as_alt, edited.scrolling_history);
        let number = match entry.kind {
          SessionKind::Local { number, .. } => Some(number),
          #[cfg(windows)]
          SessionKind::Wsl { number, .. } => Some(number),
        };
        if let Some(number) = number {
          let scrollback = edited
            .restore_scrollback
            .then(|| zhimaterm_session::file_for(number))
            .flatten();
          entry.session.set_scrollback(scrollback);
          let agent_record = edited
            .restore_agent_sessions
            .then(|| zhimaterm_session::agent::record_file(number).ok())
            .flatten();
          entry.session.set_agent_record(agent_record);
        }
      }
    }
    match saved {
      Ok(()) => Ok(()),
      Err(error) => Err(format!("已应用，但{error}")),
    }
  }

  /// 下拉被点外部收起：记下这一击，供遮罩在随后的抬起里让位。
  pub fn note_settings_press_outside(&self) {
    self.settings_press_outside_at.set(Some(Instant::now()));
  }

  /// 点遮罩是否应关闭设置模态：下拉展开中或刚被同一击收起时都不关。
  pub fn settings_backdrop_closes(&self) -> bool {
    if self.settings_dropdown_open.get() {
      return false;
    }
    let from_dropdown_press = self
      .settings_press_outside_at
      .get()
      .is_some_and(|at| at.elapsed() < Duration::from_millis(300));
    if from_dropdown_press {
      self.settings_press_outside_at.set(None);
      return false;
    }
    true
  }

  /// 打开进程详情模态：行来自运行面板列表，选择信号与列表高亮共用。
  pub fn open_process_detail(&self, entry: usize, row: ProcessRow) {
    self.probe_kill_confirm.set(None);
    self.probe_selected.set(Some(row));
    self.run_panel_focused.set(true);
    self.sidebar_filter_focused.set(false);
    self.terminal_search_focused.set(false);
    self.modal.set(Modal::ProcessDetail(entry));
  }

  /// 关闭进程详情：选择、结束确认与模态一起收掉，避免留下孤儿状态。
  pub fn close_process_detail(&self) {
    self.probe_selected.set(None);
    self.probe_kill_confirm.set(None);
    if matches!(self.modal.get(), Modal::ProcessDetail(_)) {
      self.modal.set(Modal::None);
    }
  }

  /// 打开 WSL 管理弹窗：恒落在分发版列表（ADR-056）。
  #[cfg(windows)]
  pub fn open_wsl_manager(&self) {
    crate::trace::event!("open_wsl_manager");
    self.wsl_view.set(WslView::List);
    self.wsl_dropdown_open.set(false);
    self.wsl_menu_open.set(false);
    self.run_panel_focused.set(false);
    self.modal.set(Modal::WslManager);
  }

  /// 打开设置前重新读盘：外部修好损坏文件后不必重启即可解冻。
  pub fn open_settings(&self) {
    crate::trace::event!("open_settings");
    let (store, error) = settings::Store::load();
    *self.settings.borrow_mut() = store;
    self.settings_error.set(error);
    self.settings_dropdown_open.set(false);
    self.run_panel_focused.set(false);
    self.modal.set(Modal::Settings);
  }

  pub fn set_theme_name(&self, name: &str) -> Result<(), String> {
    // 切换立即生效；落盘失败只回报，不让冻结的设置文件挡住换肤（ADR-022）。
    let saved = self.settings.borrow_mut().set_theme(name);
    crate::ui_theme::apply_with(name, &self.settings_snapshot());
    self.push_theme_and_params();
    saved
  }

  fn push_theme_and_params(&self) {
    let settings = self.settings_snapshot();
    let scheme = Arc::new(
      zhimaterm_base::theme::builtin(settings.theme.as_deref().unwrap_or("Default"))
        .unwrap_or_else(zhimaterm_base::theme::default_theme)
        .scheme,
    );
    for tab in self.tabs.get() {
      for entry in tab.entries.borrow().values() {
        entry.apply_theme(scheme.clone());
        entry.apply_params(settings.option_as_alt, settings.scrolling_history_or_default());
      }
    }
  }

  // --- 工作区 -------------------------------------------------------------

  pub fn save_workspace(&self) {
    let saved: Vec<_> = self
      .tabs
      .get()
      .into_iter()
      .filter_map(|tab| {
        let spec = tab.layout()?;
        let root = saved_node(&spec, &tab.entries.borrow())?;
        Some((
          tab.id,
          crate::workspace::SavedTab {
            root,
            name: tab.name.get(),
          },
        ))
      })
      .collect();
    // 活动下标必须相对真正写入的标签列表：不可恢复的叶会被裁掉。
    let active = saved
      .iter()
      .position(|(id, _)| Some(*id) == self.active.get())
      .unwrap_or(0);
    let tabs = saved.into_iter().map(|(_, tab)| tab).collect();
    let workspace = Workspace {
      version: crate::workspace::WORKSPACE_VERSION,
      tabs,
      active_tab: active,
      created: self.created.get(),
    };
    if let Err(error) = workspace.save() {
      log::warn!(target: "zhimaterm_app", "workspace.save_failed error={error:#}");
      self.workspace_error.set(Some(format!("{error:#}")));
    }
  }

  /// 同帧合并写盘（ADR-074 §8）：请求只递增代数，落盘由根层的 effect 在
  /// 本次提交统一执行一次。退出时的直接保存仍走 [`Self::save_workspace`]。
  pub fn request_save_workspace(&self) {
    self.save_request.update(|generation| *generation += 1);
  }

  fn restore_workspace(&self) {
    let (workspace, error) = Workspace::load();
    if let Some(error) = error {
      log::warn!(target: "zhimaterm_app", "workspace.load_failed error={error}");
      self.workspace_error.set(Some(error));
    }
    let Some(workspace) = workspace else {
      self.open_local_at(None);
      return;
    };
    self.created.set(workspace.created);
    let mut restored = 0;
    for saved in workspace.tabs {
      if let Some(tab) = self.restore_tab(saved) {
        self.tabs.update(|tabs| tabs.push(tab));
        restored += 1;
      }
    }
    if restored == 0 {
      self.open_local_at(None);
    } else {
      let tabs = self.tabs.get();
      let active = workspace.active_tab.min(tabs.len().saturating_sub(1));
      if let Some(tab) = tabs.get(active) {
        self.active.set(Some(tab.id));
        self.arm_focus_transfer(tab.id, tab.focused_pane());
        self.focus_key.set(Some((tab.id, tab.focused_pane())));
      }
    }
    self.layout_rev.update(|rev| *rev += 1);
    self.refresh_probe();
  }

  fn restore_tab(&self, saved: crate::workspace::SavedTab) -> Option<Rc<Tab>> {
    let settings = self.settings_snapshot();
    // 先只建布局并验证：无效/超限的工作区不能先 spawn 会话再丢掉，
    // 否则会留下幽灵会话与已占用的回滚编号。
    let mut probe_pane = 0u64;
    let spec = restore_spec(&saved.root, &mut probe_pane, &mut |_, _, _, _| {});
    let tree = PaneTree::from_spec(&spec)?;

    let mut pane = 0u64;
    let mut entries = HashMap::new();
    let spec = restore_spec(&saved.root, &mut pane, &mut |pane_id, number, cwd, distro| {
      let number = if number == 0 {
        let next = self.created.get() + 1;
        self.created.set(next);
        next
      } else {
        number.max(1)
      };
      #[cfg(windows)]
      if let Some(distro) = distro {
        let target = SessionTarget::Local {
          shell: LocalShell::Wsl {
            distro: distro.to_owned(),
          },
        };
        let entry = self.start_session_numbered(
          target,
          SessionKind::Wsl {
            distro: distro.to_owned(),
            number,
          },
          Some(number),
        );
        entries.insert(pane_id, entry);
        return;
      }
      #[cfg(not(windows))]
      let _ = distro;
      let target = SessionTarget::Local {
        shell: settings
          .local_shell_or_default()
          .map(PathBuf::from)
          .filter(|path| path.is_absolute())
          .map(|program| LocalShell::Program {
            program,
            cwd: cwd.clone(),
          })
          .unwrap_or(LocalShell::Default { cwd: cwd.clone() }),
      };
      let entry = self.start_session_numbered(target, SessionKind::Local { number, cwd }, Some(number));
      entries.insert(pane_id, entry);
    });
    debug_assert_eq!(spec, tree.structure().unwrap_or(spec.clone()));
    let id = self.next_entry.get();
    self.next_entry.set(id + 1);
    Some(Rc::new(Tab {
      id,
      tree: RefCell::new(tree),
      entries: RefCell::new(entries),
      name: signal(saved.name),
    }))
  }

  /// 用户自定义会话名：trim 后空串等于恢复自动标题（OSC/来源名）。
  pub fn rename_tab(&self, tab_id: usize, text: &str) {
    let Some(tab) = self.tabs.get().into_iter().find(|tab| tab.id == tab_id) else {
      return;
    };
    let next = normalized_tab_name(text);
    if tab.name.get_untracked() == next {
      return;
    }
    tab.name.set(next);
    self.request_save_workspace();
  }

  /// 拖拽排序：按 tab id 换位，活动标签按 id 保持，不受过滤列表下标影响。
  pub fn move_tab(&self, tab_id: usize, target_id: usize) {
    if tab_id == target_id {
      return;
    }
    let mut tabs = self.tabs.get();
    let Some(from) = tabs.iter().position(|tab| tab.id == tab_id) else {
      return;
    };
    let Some(to) = tabs.iter().position(|tab| tab.id == target_id) else {
      return;
    };
    let tab = tabs.remove(from);
    tabs.insert(to, tab);
    self.tabs.set(tabs);
    self.layout_rev.update(|rev| *rev += 1);
  }

  pub fn set_toast(&self, message: impl Into<String>) {
    set_timed_toast(self.toast, self.toast_generation, message.into());
  }
}

/// 会话名归一化：空串/纯空白 = 恢复自动标题。
fn normalized_tab_name(text: &str) -> Option<String> {
  let trimmed = text.trim();
  (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// 通知文案（UX-32）：带标题时「标题 — 正文」，无标题只有正文。标题与正文
/// 只随 toast 的内存信号走，不进入可落盘/可记日志的会话状态。
fn notification_text(title: &str, body: &str) -> String {
  if title.is_empty() {
    body.to_owned()
  } else {
    format!("{title} — {body}")
  }
}

fn set_timed_toast(toast: Signal<Option<String>>, generation: Signal<u64>, message: String) {
  let token = generation.get_untracked() + 1;
  generation.set(token);
  toast.set(Some(message));
  let signal = toast;
  set_timeout(std::time::Duration::from_secs(4), move || {
    if toast_timeout_owns(generation.get_untracked(), token) {
      signal.set(None);
    }
  });
}

/// 只有当前代际的 timeout 才能清掉 toast；同文案重复也必须换 token。
fn toast_timeout_owns(current: u64, token: u64) -> bool {
  current == token
}

fn process_rows(sample: &ProbeSample) -> (Vec<ProcessRow>, Vec<PortRow>) {
  let rows = sample
    .root
    .walk()
    .into_iter()
    .map(|(node, depth)| ProcessRow {
      pid: node.process.pid,
      ppid: node.process.ppid,
      name: node.process.name.clone(),
      command: node.process.command.clone(),
      exe_path: node.process.exe_path.clone(),
      rss_bytes: node.process.rss_bytes,
      depth,
    })
    .collect();
  let ports = sample
    .ports
    .iter()
    .map(|port| PortRow {
      port: port.port,
      pid: port.pid,
      addrs: port.addrs.iter().map(ToString::to_string).collect(),
    })
    .collect();
  (rows, ports)
}

/// 布局叶 → 持久化节点的递归映射；没有会话的叶被剔除，兄弟子树顶位。
fn saved_node(spec: &crate::workspace::LayoutSpec, entries: &HashMap<PaneId, Rc<SessionEntry>>) -> Option<SavedNode> {
  match spec {
    crate::workspace::LayoutSpec::Leaf(pane) => {
      let entry = entries.get(pane)?;
      match &entry.kind {
        SessionKind::Local { number, cwd } => Some(SavedNode::Local {
          number: *number,
          cwd: entry
            .cwd
            .get()
            .or_else(|| cwd.clone())
            .map(|cwd| cwd.to_string_lossy().into_owned()),
        }),
        #[cfg(windows)]
        SessionKind::Wsl { distro, number } => Some(SavedNode::Wsl {
          distro: distro.clone(),
          number: *number,
        }),
      }
    }
    crate::workspace::LayoutSpec::Split {
      axis,
      ratio,
      first,
      second,
    } => {
      let first = saved_node(first, entries);
      let second = saved_node(second, entries);
      match (first, second) {
        (Some(first), Some(second)) => Some(SavedNode::Split {
          axis: (*axis).into(),
          ratio: *ratio,
          first: Box::new(first),
          second: Box::new(second),
        }),
        (Some(node), None) | (None, Some(node)) => Some(node),
        (None, None) => None,
      }
    }
  }
}

/// 持久化节点 → 布局投影，同时为每个叶建会话。
fn restore_spec(
  node: &SavedNode,
  next_pane: &mut PaneId,
  make_local: &mut impl FnMut(PaneId, usize, Option<PathBuf>, Option<&str>),
) -> crate::workspace::LayoutSpec {
  match node {
    SavedNode::Local { number, cwd } => {
      *next_pane += 1;
      make_local(*next_pane, *number, cwd.as_deref().map(PathBuf::from), None);
      crate::workspace::LayoutSpec::Leaf(*next_pane)
    }
    SavedNode::Wsl { distro, number } => {
      // Windows 上按原分发版恢复；其他平台没有 WSL，回落默认本地 Shell
      //（ADR-021/072）。
      *next_pane += 1;
      make_local(*next_pane, *number, None, Some(distro));
      crate::workspace::LayoutSpec::Leaf(*next_pane)
    }
    SavedNode::Split {
      axis,
      ratio,
      first,
      second,
    } => crate::workspace::LayoutSpec::Split {
      axis: (*axis).into(),
      ratio: (*ratio).clamp(0.15, 0.85),
      first: Box::new(restore_spec(first, next_pane, make_local)),
      second: Box::new(restore_spec(second, next_pane, make_local)),
    },
  }
}

/// 侧栏标题里的工作目录（ADR-053/074）：home 前缀按组件边界缩写为 `~`
/// （home 本身就是 `~`，其余段用平台分隔符接上——Unix `~/x`、Windows
/// `~\x`，避免混排）；非 home 路径原样（Windows 自然带 `C:\` 盘符）；
/// home 拿不到（`HOME`/`USERPROFILE` 都未设）时同样原样。设置模态
/// Agent hooks 页的配置文件路径用同一显示，全应用只有这一种「把 home
/// 缩写成 `~`」的写法。
pub(crate) fn sidebar_cwd(cwd: &std::path::Path, home: Option<&std::path::Path>) -> String {
  match home.and_then(|home| home_abbrev(cwd, home)) {
    Some(abbrev) => abbrev,
    None => cwd.display().to_string(),
  }
}

/// cwd 在 home 子树内的 `~` 缩写；None = 不在（调用方原样显示）。
/// 逐组件比较保证边界（`/Users/tester2` 不是 `/Users/tester` 的子目录）。
fn home_abbrev(cwd: &std::path::Path, home: &std::path::Path) -> Option<String> {
  let mut rest = cwd.iter();
  for part in home.iter() {
    match rest.next() {
      Some(cwd_part) if path_parts_equal(cwd_part, part) => {}
      _ => return None,
    }
  }
  let mut abbreviated = String::from("~");
  for part in rest {
    abbreviated.push(std::path::MAIN_SEPARATOR);
    abbreviated.push_str(&part.to_string_lossy());
  }
  Some(abbreviated)
}

/// 路径组件相等：Windows 路径大小写不敏感（`C:\Users` 与 `c:\users` 是同一
/// 目录，cmd 的 cd 保留手打大小写而 PEB 如实上报），逐组件小写比较；其余
/// 平台路径大小写敏感，按字节比较。
fn path_parts_equal(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
  #[cfg(windows)]
  {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
  }
  #[cfg(not(windows))]
  {
    a == b
  }
}

#[cfg(test)]
mod tests {
  use super::{
    PENDING_INPUT_LIMIT, PendingInput, PendingInputQueue, begin_paste_slot, begin_probe_stream, complete_paste_slot,
    drain_pending_inputs, finish_probe_stream, normalized_tab_name, notification_text, probe_stream_is_current,
    reliable_mouse_action, report_focus_edge, restore_spec, run_probe_target, step_font_size, submit_input_to,
    toast_timeout_owns,
  };
  use crate::workspace::{LayoutSpec, SavedNode};
  use std::cell::Cell;
  use std::collections::HashMap;
  use zhimaterm_base::input::{CellSide, GestureModifiers, KeyInput, MouseAction, MouseButton, MouseGesture};
  use zhimaterm_session::CommandError;

  #[test]
  fn tab_names_trim_and_empty_restores_the_automatic_title() {
    assert_eq!(normalized_tab_name("  build  "), Some("build".to_owned()));
    assert_eq!(normalized_tab_name("   "), None);
    assert_eq!(normalized_tab_name(""), None);
  }

  #[test]
  fn transient_font_steps_are_one_point_and_clamped() {
    assert_eq!(step_font_size(13.5, 1), 14.5);
    assert_eq!(step_font_size(13.5, -1), 12.5);
    assert_eq!(step_font_size(13.5, 8), 14.5, "一次调用只走 1pt");
    assert_eq!(step_font_size(6.0, -1), 6.0);
    assert_eq!(step_font_size(72.0, 1), 72.0);
  }

  #[test]
  fn probe_runs_only_for_the_open_panel_and_focused_entry() {
    assert_eq!(run_probe_target(false, Some(7)), None);
    assert_eq!(run_probe_target(false, None), None);
    assert_eq!(run_probe_target(true, None), None);
    assert_eq!(run_probe_target(true, Some(7)), Some(7));
  }

  #[test]
  fn notification_text_joins_a_non_empty_title() {
    assert_eq!(notification_text("部署", "完成"), "部署 — 完成");
    assert_eq!(notification_text("", "构建完成"), "构建完成");
  }

  #[test]
  fn a_stale_toast_timeout_does_not_clear_the_newer_same_message() {
    assert!(toast_timeout_owns(2, 2), "当前代际的 timeout 应清掉自己的 toast");
    assert!(
      !toast_timeout_owns(2, 1),
      "同文案重发后，旧代际 timeout 不得清掉新 toast"
    );
  }

  /// 工作区恢复必须把 WSL 分发版带到回调，Windows 才能按原发行版重建；
  /// 非 Windows 的回落由回调一侧决定（本测试只守住信息没有在这里丢掉）。
  #[test]
  fn restore_spec_keeps_the_wsl_distro() {
    let node = SavedNode::Wsl {
      distro: "Ubuntu-24.04".to_owned(),
      number: 7,
    };
    let mut pane = 0;
    let mut seen = Vec::new();
    let spec = restore_spec(&node, &mut pane, &mut |pane, number, cwd, distro| {
      seen.push((pane, number, cwd, distro.map(str::to_owned)));
    });
    assert_eq!(spec, LayoutSpec::Leaf(1));
    assert_eq!(seen, vec![(1, 7, None, Some("Ubuntu-24.04".to_owned()))]);
  }

  fn pending_text(text: &str) -> PendingInput {
    PendingInput::Text(text.to_owned())
  }

  fn pending_key(key: &str) -> PendingInput {
    PendingInput::Key(KeyInput {
      key: key.to_owned(),
      key_char: None,
      control: false,
      alt: false,
      shift: false,
    })
  }

  fn pending_paste(text: &str) -> PendingInput {
    PendingInput::Paste(text.to_owned())
  }

  fn pending_mouse(action: MouseAction) -> PendingInput {
    PendingInput::Mouse(MouseGesture {
      action,
      column: 4,
      row: 2,
      side: CellSide::Left,
      modifiers: GestureModifiers::default(),
    })
  }

  #[test]
  fn pending_inputs_drain_in_fifo_order() {
    let mut queue = PendingInputQueue::new();
    let mut results = HashMap::new();
    assert!(queue.push(pending_text("a")));
    assert!(queue.push(pending_key("enter")));
    assert!(queue.push(pending_paste("b")));

    let mut sent = Vec::new();
    assert!(drain_pending_inputs(&mut queue, &mut results, |input| {
      sent.push(input.clone());
      Ok(())
    }));
    assert_eq!(sent, vec![pending_text("a"), pending_key("enter"), pending_paste("b")]);
    assert!(queue.is_empty(), "成功投递后应排空队列");
  }

  #[test]
  fn pending_inputs_keep_the_front_after_queue_full() {
    let mut queue = PendingInputQueue::new();
    let mut results = HashMap::new();
    assert!(queue.push(pending_text("a")));
    assert!(queue.push(pending_key("enter")));

    let mut attempts = 0;
    assert!(!drain_pending_inputs(&mut queue, &mut results, |_| {
      attempts += 1;
      Err(CommandError::QueueFull)
    }));
    assert_eq!(attempts, 1, "QueueFull 后本帧应停止");
    assert_eq!(queue.len(), 2);
    assert_eq!(queue.front(), Some(&pending_text("a")), "队首不得被跳过或重复消费");

    let mut sent = Vec::new();
    assert!(drain_pending_inputs(&mut queue, &mut results, |input| {
      sent.push(input.clone());
      Ok(())
    }));
    assert_eq!(sent, vec![pending_text("a"), pending_key("enter")]);
  }

  #[test]
  fn copy_selection_is_retained_under_queue_full() {
    let mut queue = PendingInputQueue::new();
    let mut results = HashMap::new();
    assert!(
      submit_input_to(&mut queue, PendingInput::Copy, |_| Err(CommandError::QueueFull)),
      "QueueFull 后复制仍应进入 pending"
    );
    assert_eq!(queue.front(), Some(&PendingInput::Copy));

    let mut sent = Vec::new();
    assert!(drain_pending_inputs(&mut queue, &mut results, |input| {
      sent.push(input.clone());
      Ok(())
    }));
    assert_eq!(sent, vec![PendingInput::Copy]);
    assert!(queue.is_empty());
  }

  #[test]
  fn pending_inputs_clear_and_stop_on_closed() {
    let mut queue = PendingInputQueue::new();
    let mut results = HashMap::new();
    assert!(queue.push(pending_text("a")));
    assert!(queue.push(pending_paste("b")));

    let mut attempts = 0;
    assert!(drain_pending_inputs(&mut queue, &mut results, |_| {
      attempts += 1;
      Err(CommandError::Closed)
    }));
    assert_eq!(attempts, 1, "Closed 是终态，不得继续重试");
    assert!(queue.is_empty(), "Closed 应清空所有 pending 输入");
    assert!(queue.is_closed());
    assert!(results.is_empty(), "Closed 也应丢弃未投递的粘贴结果");
    assert!(!queue.push(pending_text("later")), "关闭后不得再增长");
  }

  #[test]
  fn pending_inputs_enforce_a_bounded_limit() {
    let mut queue = PendingInputQueue::with_limit(2);
    assert!(queue.push(pending_paste("a")));
    assert!(queue.push(pending_key("enter")));
    assert!(!queue.push(pending_key("tab")), "超过上限的新输入必须被拒绝");
    assert_eq!(queue.len(), 2);
    assert_eq!(queue.front(), Some(&pending_paste("a")));
    assert_eq!(PendingInputQueue::new().limit, PENDING_INPUT_LIMIT);
  }

  #[test]
  fn focus_edge_enters_pending_on_queue_full_and_dedups_once_accepted() {
    let mut queue = PendingInputQueue::new();
    let mut results = HashMap::new();
    let focus_report = Cell::new(Some(false));
    assert!(report_focus_edge(&mut queue, &focus_report, true, |_| {
      Err(CommandError::QueueFull)
    }));
    assert_eq!(focus_report.get(), Some(true), "进入 pending 也算已接受");
    assert_eq!(queue.front(), Some(&PendingInput::Focus(true)));

    assert!(report_focus_edge(&mut queue, &focus_report, true, |_| {
      panic!("同值边沿不得再次入队")
    }));
    assert_eq!(queue.len(), 1, "已接受的焦点边沿不得重复入队");

    let mut sent = Vec::new();
    assert!(drain_pending_inputs(&mut queue, &mut results, |input| {
      sent.push(input.clone());
      Ok(())
    }));
    assert_eq!(sent, vec![PendingInput::Focus(true)]);
  }

  #[test]
  fn rejected_focus_edge_is_not_marked_and_can_be_retried() {
    let mut queue = PendingInputQueue::with_limit(1);
    let mut results = HashMap::new();
    assert!(queue.push(pending_key("x")));
    let focus_report = Cell::new(Some(false));
    assert!(!report_focus_edge(&mut queue, &focus_report, true, |_| {
      Err(CommandError::QueueFull)
    }));
    assert_eq!(focus_report.get(), Some(false), "pending 也满时不得把边沿标成已发");
    assert_eq!(queue.front(), Some(&pending_key("x")));

    let mut sent = Vec::new();
    assert!(drain_pending_inputs(&mut queue, &mut results, |input| {
      sent.push(input.clone());
      Ok(())
    }));
    assert_eq!(sent, vec![pending_key("x")]);
    assert!(report_focus_edge(&mut queue, &focus_report, true, |_| Ok(())));
    assert_eq!(focus_report.get(), Some(true));
  }

  #[test]
  fn pending_text_merges_with_tail_without_evicting_entries() {
    let mut queue = PendingInputQueue::with_limit(2);
    assert!(queue.push(pending_key("enter")));
    assert!(queue.push(pending_text("a")));
    assert!(queue.push(pending_text("b")), "队尾 Text 满载时仍可无损合并");
    assert_eq!(queue.len(), 2, "合并不增加条目，也不得挤掉已有条目");
    assert_eq!(queue.front(), Some(&pending_key("enter")));

    let mut queue = PendingInputQueue::with_limit(2);
    let mut results = HashMap::new();
    assert!(queue.push(pending_text("a")));
    assert!(queue.push(pending_key("enter")));
    assert!(!queue.push(pending_text("b")), "队尾不是 Text 时满载必须拒绝");
    assert_eq!(queue.len(), 2, "拒绝新文本不得驱逐旧条目");
    let mut sent = Vec::new();
    assert!(drain_pending_inputs(&mut queue, &mut results, |input| {
      sent.push(input.clone());
      Ok(())
    }));
    assert_eq!(sent, vec![pending_text("a"), pending_key("enter")]);
  }

  #[test]
  fn mouse_press_and_release_keep_fifo_under_queue_full() {
    let press = pending_mouse(MouseAction::Press {
      button: MouseButton::Left,
      click_count: 1,
    });
    let release = pending_mouse(MouseAction::Release(MouseButton::Left));
    let mut queue = PendingInputQueue::new();
    let mut results = HashMap::new();
    assert!(
      submit_input_to(&mut queue, press.clone(), |_| { Err(CommandError::QueueFull) }),
      "QueueFull 后 press 仍应进入 pending"
    );
    assert!(submit_input_to(&mut queue, release.clone(), |_| {
      panic!("队列非空时 release 必须排在 press 后面")
    }));
    assert_eq!(queue.len(), 2);

    let mut sent = Vec::new();
    assert!(drain_pending_inputs(&mut queue, &mut results, |input| {
      sent.push(input.clone());
      Ok(())
    }));
    assert_eq!(sent, vec![press, release]);
  }

  #[test]
  fn only_press_and_release_are_reliable_mouse_actions() {
    assert!(reliable_mouse_action(MouseAction::Press {
      button: MouseButton::Left,
      click_count: 1,
    }));
    assert!(reliable_mouse_action(MouseAction::Release(MouseButton::Right)));
    assert!(!reliable_mouse_action(MouseAction::Motion(Some(MouseButton::Left))));
    assert!(!reliable_mouse_action(MouseAction::Wheel(
      zhimaterm_base::input::WheelDirection::Down,
      3
    )));
  }

  #[test]
  fn paste_slot_blocks_following_inputs_until_completed() {
    let mut queue = PendingInputQueue::new();
    let mut results = HashMap::new();
    let next = Cell::new(0);
    let id = begin_paste_slot(&mut queue, &next).expect("空队列应能占位");
    assert!(queue.push(pending_text("after")));

    let mut sent = Vec::new();
    assert!(!drain_pending_inputs(&mut queue, &mut results, |input| {
      sent.push(input.clone());
      Ok(())
    }));
    assert!(sent.is_empty(), "未完成的粘贴槽必须阻塞后续输入");
    assert_eq!(queue.len(), 2);

    assert!(complete_paste_slot(
      &mut queue,
      &mut results,
      id,
      Some("pasted".to_owned())
    ));
    let mut sent = Vec::new();
    assert!(drain_pending_inputs(&mut queue, &mut results, |input| {
      sent.push(input.clone());
      Ok(())
    }));
    assert_eq!(sent, vec![pending_paste("pasted"), pending_text("after")]);
  }

  #[test]
  fn empty_paste_slot_is_removed_and_unblocks_the_queue() {
    let mut queue = PendingInputQueue::new();
    let mut results = HashMap::new();
    let next = Cell::new(0);
    let id = begin_paste_slot(&mut queue, &next).expect("空队列应能占位");
    assert!(queue.push(pending_text("after")));
    assert!(complete_paste_slot(&mut queue, &mut results, id, None));
    assert_eq!(queue.front(), Some(&pending_text("after")), "空粘贴应移除占位");

    let mut sent = Vec::new();
    assert!(drain_pending_inputs(&mut queue, &mut results, |input| {
      sent.push(input.clone());
      Ok(())
    }));
    assert_eq!(sent, vec![pending_text("after")]);

    let mut queue = PendingInputQueue::new();
    let mut results = HashMap::new();
    let next = Cell::new(0);
    let id = begin_paste_slot(&mut queue, &next).expect("空队列应能占位");
    assert!(queue.push(pending_text("after")));
    assert!(complete_paste_slot(&mut queue, &mut results, id, Some(String::new())));
    assert_eq!(queue.front(), Some(&pending_text("after")), "空字符串同样移除占位");
  }

  #[test]
  fn stale_probe_stream_cannot_end_the_new_generation() {
    let active = Cell::new(false);
    let generation = Cell::new(0);
    let first = begin_probe_stream(&active, &generation).expect("无活动流时应能启动");
    assert!(probe_stream_is_current(&active, &generation, first));

    active.set(false);
    let second = begin_probe_stream(&active, &generation).expect("停止后应能重启");
    assert_eq!(second, first + 1);
    assert!(!probe_stream_is_current(&active, &generation, first));

    finish_probe_stream(&active, &generation, first);
    assert!(active.get(), "旧流结束不得关掉新代际");
    assert!(probe_stream_is_current(&active, &generation, second));

    finish_probe_stream(&active, &generation, second);
    assert!(!active.get(), "当前流结束才清活动标记");
  }

  mod sidebar_cwd_tests {
    use super::super::sidebar_cwd;
    use std::path::Path;

    /// home 前缀按组件边界缩写（ADR-053/074）：home 本身是 `~`，home 下
    /// 的路径用平台分隔符接在 `~` 后；前缀只差字符串不差组件的不算 home
    /// 子目录。Windows 另有大小写不敏感比较（PEB 如实上报 cmd 手打的大小写）。
    #[test]
    fn home_prefix_is_abbreviated_on_component_boundaries() {
      // 路径形态与期望值随平台：分隔符来自 MAIN_SEPARATOR，不硬编码
      let (home, sub, foreign, other) = if cfg!(windows) {
        (
          Path::new(r"C:\Users\tester"),
          Path::new(r"C:\Users\tester\owner\zhimaterm"),
          Path::new(r"C:\Users\tester2"),
          Path::new(r"C:\tmp"),
        )
      } else {
        (
          Path::new("/Users/tester"),
          Path::new("/Users/tester/owner/zhimaterm"),
          Path::new("/Users/tester2"),
          Path::new("/tmp"),
        )
      };
      let sep = std::path::MAIN_SEPARATOR;
      assert_eq!(sidebar_cwd(home, Some(home)), "~");
      assert_eq!(sidebar_cwd(sub, Some(home)), format!("~{sep}owner{sep}zhimaterm"));
      // foreign 与 home 只是字符串前缀相同，不是子目录，原样显示
      assert_eq!(sidebar_cwd(foreign, Some(home)), foreign.display().to_string());
      // 非 home 路径原样（Windows 上即带盘符的 C:\Work 形态）
      assert_eq!(sidebar_cwd(other, Some(home)), other.display().to_string());
      // Windows：home 前缀逐组件小写比较，手打大小写也能缩写成 `~`
      #[cfg(windows)]
      assert_eq!(
        sidebar_cwd(Path::new(r"C:\USERS\TESTER\owner"), Some(home)),
        format!("~{sep}owner")
      );
    }

    /// home 拿不到（`HOME`/`USERPROFILE` 都未设）时路径原样显示，不猜测。
    #[test]
    fn paths_show_verbatim_when_home_is_unknown() {
      assert_eq!(sidebar_cwd(Path::new("/Users/tester/proj"), None), "/Users/tester/proj");
    }
  }
}
