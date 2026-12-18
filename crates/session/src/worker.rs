//! 会话 worker：独占 PTY、子进程与终端模型，事件驱动地串行处理命令与输出。
//!
//! 三条设计约束决定这里的结构（都是实测出来的，改动前请先看 README 的性能一节）：
//! 1. 命令优先：输入延迟不能被输出量拖累，所以每轮先排空命令队列。
//! 2. 输出合并：一个 8 KiB 输出块算一次全屏快照会让 worker 打满一个核心，
//!    因此每轮把所有待处理输出一次解析完，再按帧间隔发一帧。
//! 3. 无轮询空转：命令、输出、补帧定时器三者一起等待，空闲终端零唤醒。

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::agent::{self, AgentRecordIdentity, AgentSessionRecord};
use super::osc::OscScanner;
use super::program_resume::{self, ReportAction};
use super::scrollback;
use super::transport::{self, Transport};
use anyhow::{Context, Result};
use smol::channel::{Receiver, Sender, TrySendError};

use super::{
  ControlEvent, ExitReason, ForwardEvent, ForwardEvents, PointerShape, SHUTDOWN_STEP_TIMEOUT, SessionCommand,
  SessionConfig, SessionExit, SessionTarget, StartupSize,
};
use zhimaterm_base::input::{MouseAction, MouseButton, MouseGesture, WheelDirection};
use zhimaterm_terminal::WindowSize;
use zhimaterm_terminal::backend::BackendKind;
use zhimaterm_terminal::{MouseDispatch, SelectionKind, StoredLine, TermRequest, TerminalModel, TerminalSnapshot};

/// 帧间隔：刷屏时把快照成本压到几个百分点，同时保证回显最多等一帧。
const FRAME_INTERVAL: Duration = Duration::from_millis(8);
/// 初始尺寸等待上限（ADR-046）。UI 起的格在首帧 layout 后必上报一次真实行列
/// （`last_size` 初始 (0,0)，首帧必发 Resize），正常路径一帧内就绪；到点兜底
/// 是给 layout 迟迟没有发生的异常路径留的恢复边界。
const STARTUP_SIZE_WAIT: Duration = Duration::from_millis(250);
/// 单轮解析输出的时间上限。持续刷屏时输出队列不会空，
/// 只有限时才能让循环回到发帧和终态检查。
const DRAIN_BUDGET: Duration = Duration::from_millis(2);
/// reader -> worker 的有界队列：worker 落后时由 PTY 内核缓冲背压，而不是无限堆积内存。
const OUTPUT_QUEUE_CAPACITY: usize = 32;
/// resize 尾沿节流的静默期（ADR-052）：连续 Resize（拖窗口/拖分屏边）期间
/// 模型 reflow 与 PTY 的 SIGWINCH 按此节奏应用最新值，静止后最迟一个静默期
/// 收敛；单次 resize（开合面板）无前置应用，立即生效、零新增延迟。
const RESIZE_QUIET: Duration = Duration::from_millis(50);

/// worker 的会话级可变状态：本地拖选与 UI 上报的度量。
#[derive(Default)]
struct SessionState {
  /// 本地拖选是否进行中
  selecting: bool,
  /// 单元格像素尺寸，由 UI 上报；CSI 14t 应答与 PTY 像素尺寸都要用
  cell_size: (u16, u16),
}

/// 等待结果：四种来源任一就绪即回到主循环；返回 None 表示来源已关闭。
enum Wakeup {
  Command(SessionCommand),
  Output(ReaderEvent),
  /// 补帧到点：还有内容没发出去，但还没到上一帧间隔。
  Tick,
  /// 子进程退出信号（Windows 本地会话；EOF 不可靠时的唤醒源）
  ChildExit,
}

/// Resize 的完整几何（列、行、格像素）：节流暂存与应用共用一份载荷。
type ResizeGeometry = (usize, usize, (u16, u16));

/// Resize 尾沿节流的决策核（ADR-052）：纯时间逻辑、无终端与传输副作用，
/// 应用动作由调用方执行。规则：距上次应用已过静默期的命令立即应用；
/// 静默期内的命令只暂存最新值，到点检查时应用并重置窗口。连续命令流
/// 因此按 ≥ 静默期的节奏应用最新值（拖拽期间内容持续跟进），队列里排队的
/// 中间尺寸自然合并为最新一条。
struct ResizeGate {
  pending: Option<ResizeGeometry>,
  last_applied: Option<Instant>,
}

impl ResizeGate {
  fn new() -> Self {
    Self {
      pending: None,
      last_applied: None,
    }
  }

  /// 收到一条 Resize：立即应用返回 Some；静默期内暂存最新值返回 None。
  fn offer(&mut self, geometry: ResizeGeometry, now: Instant) -> Option<ResizeGeometry> {
    let due = self
      .last_applied
      .is_none_or(|at| now.duration_since(at) >= RESIZE_QUIET);
    if due {
      self.last_applied = Some(now);
      Some(geometry)
    } else {
      self.pending = Some(geometry);
      None
    }
  }

  /// 到点检查：暂存值距上次应用已过静默期就交出应用；未到点返回 None。
  fn due(&mut self, now: Instant) -> Option<ResizeGeometry> {
    let geometry = self.pending?;
    if self
      .last_applied
      .is_some_and(|at| now.duration_since(at) < RESIZE_QUIET)
    {
      return None;
    }
    self.pending = None;
    self.last_applied = Some(now);
    Some(geometry)
  }

  /// 下一次需要醒来的等待：有暂存值时到静默期满为止，没有则不参与等待。
  fn next_wakeup(&self, now: Instant) -> Option<Duration> {
    self.pending?;
    let applied = self.last_applied?;
    Some(RESIZE_QUIET.saturating_sub(now.duration_since(applied)))
  }
}

/// 会话模型按启动几何出生（ADR-046 的尺寸就绪开工）。行列与格像素一起
/// 落到核心：几何查询的自答与图像放置都以核心侧格像素为准，只按行列建
/// 模型会让新会话在窗口变化前像素查询不应答、图像不显示（ADR-065 修订 1）。
fn new_terminal(backend: BackendKind, (columns, lines, cell_size): ResizeGeometry, history: usize) -> TerminalModel {
  let mut terminal = TerminalModel::with_backend(backend, columns, lines, history);
  terminal.apply_geometry(columns, lines, cell_size.0, cell_size.1);
  terminal
}

/// 应用一次 resize（节流后的唯一副作用点）：模型 reflow、恢复门控灌入与
/// PTY/SIGWINCH 在这里一次完成——三类代价对一串中间尺寸只各付一次。
fn apply_resize(
  (columns, lines, cell_size): ResizeGeometry,
  transport: &mut Transport,
  terminal: &mut TerminalModel,
  state: &mut SessionState,
  restore_hold: &mut Option<RestoreHold>,
) -> Result<()> {
  let columns = columns.max(2);
  let lines = lines.max(1);
  state.cell_size = cell_size;
  let lines_grew = lines > terminal.size().1;
  terminal.apply_geometry(columns, lines, cell_size.0, cell_size.1);
  // 灌入先于 SIGWINCH 发出：shell 因尺寸变化重画的提示符落在清屏后的空屏上
  advance_restore_hold(restore_hold, terminal, lines_grew);
  transport.resize(columns, lines, state.cell_size)
}

/// 尺寸就绪阶段的产出（ADR-046）：open、模型与回滚恢复都要在最终行列上发生。
/// 等待期间到达的其他命令原样带回，由 `run` 按既有语义在主循环前补处理。
/// `size_trusted` 标记行列是否来自 UI 的 Resize（尺寸权威信号）——超时兜底
/// 的 fallback 尺寸只够 PTY 开工，不够承载回滚灌入（ADR-049）。
struct Startup {
  columns: usize,
  lines: usize,
  cell_size: (u16, u16),
  size_trusted: bool,
  deferred: Vec<SessionCommand>,
}

/// 回滚恢复的门控（ADR-049）：灌入只发生在可信尺寸上。
///
/// 尺寸不可信开工（超时兜底）时恢复内容留在手里，等首个 Resize（尺寸权威
/// 信号）到达才灌入；灌入后、子进程首字节前，行数增长的 resize 会把灌入的
/// 内容吸回视口——这个窗口里视口与历史只可能含恢复内容，清掉重灌无损失。
/// 首个输出字节到达即关闭窗口（置回 None）：之后的 resize 是用户行为，
/// 吸回历史是所有终端的标准语义，不干预。
enum RestoreHold {
  /// 尺寸不可信开工：内容在手，等首个 Resize 灌入
  Pending { lines: Vec<StoredLine>, divider: String },
  /// 已灌入、首字节未到：增行 resize 清掉按新尺寸重灌
  Armed { lines: Vec<StoredLine>, divider: String },
}

/// Resize 应用后推进门控（ADR-049）。Pending：尺寸权威信号已到，按当前
/// 尺寸灌入，fallback 期 shell 打出的内容随滚入技巧归档进历史。
/// Armed：首字节未到时行数增长会吸回灌入内容，清掉按新尺寸重灌。
fn advance_restore_hold(hold: &mut Option<RestoreHold>, terminal: &mut TerminalModel, lines_grew: bool) {
  match hold.take() {
    Some(RestoreHold::Pending { lines, divider }) => {
      terminal.restore_scrollback_styled(&lines, &divider);
      *hold = Some(RestoreHold::Armed { lines, divider });
    }
    Some(RestoreHold::Armed { lines, divider }) if lines_grew => {
      terminal.clear_viewport_and_history();
      terminal.restore_scrollback_styled(&lines, &divider);
      *hold = Some(RestoreHold::Armed { lines, divider });
    }
    Some(other) => *hold = Some(other),
    None => {}
  }
}

/// 回滚文件只能被已含恢复内容的模型覆盖（ADR-049）：Pending 意味着开工
/// 尺寸不可信、恢复从未灌入，此时写盘会把上一份历史抹成空屏。
fn restore_poured(hold: &Option<RestoreHold>) -> bool {
  !matches!(hold, Some(RestoreHold::Pending { .. }))
}

/// 等待 UI 上报真实行列。`Resize` 是尺寸的权威信号；期间积压的其他命令不能
/// 丢——主题等设置在 spawn 后立刻发出，早于首帧 Resize。连续多条 Resize 取
/// 最后一条：首帧 layout 可能连报两帧尺寸，恢复要按最终那条折行。返回 None
/// 表示等待期间会话被关闭（或命令通道断开）。
fn wait_startup_size(commands: &Receiver<SessionCommand>, requested: StartupSize, wait: Duration) -> Option<Startup> {
  // Fixed 是权威尺寸：不经等待，命令原样留在队列里给主循环排空
  let (mut columns, mut lines) = match requested {
    StartupSize::Fixed(columns, lines) => {
      return Some(Startup {
        columns,
        lines,
        cell_size: (0, 0),
        size_trusted: true,
        deferred: Vec::new(),
      });
    }
    StartupSize::AwaitLayout { fallback } => fallback,
  };
  let deadline = Instant::now() + wait;
  let mut cell_size = (0, 0);
  let mut size_ready = false;
  let mut deferred = Vec::new();
  loop {
    // 排空积压：Resize 取最新一条（首帧可能连报两帧尺寸），其余带回
    while let Ok(command) = commands.try_recv() {
      match command {
        SessionCommand::Resize {
          columns: reported,
          lines: reported_lines,
          cell_width,
          cell_height,
        } => {
          columns = reported;
          lines = reported_lines;
          cell_size = (cell_width, cell_height);
          size_ready = true;
        }
        SessionCommand::Close => return None,
        other => deferred.push(other),
      }
    }
    if size_ready {
      return Some(Startup {
        columns,
        lines,
        cell_size,
        size_trusted: true,
        deferred,
      });
    }
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
      // 超时兜底：尺寸不可信（ADR-049）——PTY 按它开工，回滚灌入等首个 Resize
      return Some(Startup {
        columns,
        lines,
        cell_size,
        size_trusted: false,
        deferred,
      });
    };
    match smol::block_on(smol::future::or(async { commands.recv().await.map(Some) }, async {
      smol::Timer::after(remaining).await;
      Ok(None)
    })) {
      // 回到循环顶再排空：同帧连发的多条 Resize 取最后一条，排到的
      // Close 仍然生效
      Ok(Some(SessionCommand::Resize {
        columns: reported,
        lines: reported_lines,
        cell_width,
        cell_height,
      })) => {
        columns = reported;
        lines = reported_lines;
        cell_size = (cell_width, cell_height);
        size_ready = true;
      }
      Ok(Some(SessionCommand::Close)) => return None,
      Ok(Some(other)) => deferred.push(other),
      // Ok(None) 只能是定时器到点，回循环顶由 deadline 检查兜底返回；
      // Err 是通道关闭，等价会话被丢弃
      Ok(None) => {}
      Err(_) => return None,
    }
  }
}

pub(super) fn run(
  config: SessionConfig,
  commands: Receiver<SessionCommand>,
  control: Sender<ControlEvent>,
  frames: Sender<TerminalSnapshot>,
) -> Result<()> {
  let SessionConfig {
    size,
    target,
    number,
    backend,
    history,
    scrollback,
    agent_record,
    cwd_integration,
  } = config;
  // 本地格才采工作目录、才有回滚文件（ADR-039）：目标在建立连接后即被
  // 释放，这里先记下类别
  let is_local = matches!(target, SessionTarget::Local { .. });

  // 尺寸就绪再开工（ADR-046）：PTY 的行列是子进程的出生属性，回滚恢复也
  // 要在最终宽度上折行。等待期间被关闭则无可收尾的资源，回滚文件也不能
  // 拿空模型覆盖上一份。
  let Some(startup) = wait_startup_size(&commands, size, STARTUP_SIZE_WAIT) else {
    emit_control(
      &control,
      ControlEvent::Exited(SessionExit {
        description: "会话已关闭".into(),
        reason: ExitReason::Closed,
      }),
    );
    return Ok(());
  };

  // 连接期间 UI 可能又报过尺寸（信任弹窗这类等待）：用它做主网格与远端
  // PTY 的修正，否则远端会以默认尺寸开场，光标位置与本地网格不一致。
  let mut pending_resize: Option<(usize, usize, (u16, u16))> = None;
  let transport = {
    let mut asks = UiAsks {
      commands: &commands,
      control: &control,
      pending_resize: &mut pending_resize,
    };
    transport::open(
      &target,
      startup.columns,
      startup.lines,
      number,
      cwd_integration,
      &mut asks,
    )?
  };
  // 凭据只用于建立连接：认证一结束就抹掉并释放，不让它在整个会话生命周期里留着
  drop(target);

  // 连接期（信任/密码弹窗等待）UI 报过的 Resize 同样是可信尺寸：模型已按
  // 它出生，灌入也不必再等
  let size_trusted = startup.size_trusted || pending_resize.is_some();
  let (columns, lines, cell_size) = pending_resize.unwrap_or((startup.columns, startup.lines, startup.cell_size));

  let mut transport = transport;
  // 连接期附带产物（SFTP/监控/转发/LANG）一条路径取出，经控制事件交给 UI
  let extras = transport.take_extras();
  // 开机标题只在请求分派时比对，先移出避免随 extras 全程携带
  let boot_title = extras.boot_title;
  let reader = transport.take_reader();
  let (output_tx, output_rx) = smol::channel::bounded(OUTPUT_QUEUE_CAPACITY);
  let reader_thread = spawn_reader(reader, output_tx);

  let mut writer = Some(transport.take_writer());
  // 一次性信号：收到后置 None，通道关闭的 recv 立即就绪，不能再参与等待组合
  let mut child_exit = transport.take_exit_signal();
  let mut terminal = new_terminal(backend, (columns, lines, cell_size), history);
  let shell_pid = extras.shell_pid;
  let mut agent_resume = AgentResumeState::new(extras.osc7577_token, agent_record, shell_pid);
  let mut cwd_reports = CwdIntegrationState::new(cwd_integration && is_local);
  // 回滚灌入门控（ADR-049）：可信尺寸开工即灌；超时兜底的尺寸只够 PTY
  // 开工，内容留在手里等首个 Resize——否则列数不对（满宽背景行被折行
  // 撕裂），行数随后的修正还会把灌入内容吸回视口。
  let mut restore_hold: Option<RestoreHold> = None;
  if let Some(path) = &scrollback {
    if size_trusted {
      scrollback::restore(path, &mut terminal, history);
    } else if let Some((lines, divider)) = scrollback::read(path, history) {
      restore_hold = Some(RestoreHold::Pending { lines, divider });
    }
  }
  // 回滚状态按「本地格」建，不按「有回滚文件」建：工作目录采样挂在这里，
  // 关掉回滚（path 为 None）只停写盘，不能连带停掉 cwd 上报（ADR-039）。
  // 保留窗口取滚动历史设置：与终端内存里的历史同量级。SSH 格与非本地
  // 测试不建，省掉每 2 秒一次的 lsof。
  let mut scrollback_state = is_local.then(|| ScrollbackState::new(scrollback, shell_pid, history));
  let mut resize_gate = ResizeGate::new();
  let mut pending_frame: Option<TerminalSnapshot> = None;
  let mut dirty = true;
  // 起始时间回拨一个帧间隔，保证首帧立即发出
  let mut last_frame = Instant::now().checked_sub(FRAME_INTERVAL).unwrap_or_else(Instant::now);
  let mut first_command: Option<SessionCommand> = None;
  let mut first_output: Option<ReaderEvent> = None;
  let mut closing = false;
  let mut output_closed = false;
  let mut state = SessionState {
    cell_size,
    ..SessionState::default()
  };

  emit_control(&control, ControlEvent::Started);
  if let Some(status) = extras.lang_status {
    emit_control(&control, ControlEvent::LangStatus(status));
  }
  if let Some((handle, events)) = extras.sftp {
    emit_control(&control, ControlEvent::SftpReady(handle, events));
  }
  if let Some(events) = extras.monitor {
    emit_control(&control, ControlEvent::MonitorReady(events));
  }
  if let Some(handle) = extras.probe {
    emit_control(&control, ControlEvent::ProbeReady(handle));
  }
  if let Some(probe) = extras.foreground_probe {
    emit_control(&control, ControlEvent::ForegroundProbeReady(probe));
  }
  if let Some(events) = extras.forward {
    emit_control(&control, ControlEvent::ForwardReady(events));
  }

  // 尺寸等待期间积压的命令按既有语义补处理（ADR-046）：主题等设置在 spawn
  // 后立刻发出，必须赶在首帧前生效；此时 writer/模型已就绪，处理点与旧时序
  // 「主循环首轮排空积压」一致
  for command in startup.deferred {
    let outcome = apply_command(
      command,
      &mut transport,
      &mut writer,
      &mut terminal,
      &mut state,
      &mut restore_hold,
      &mut scrollback_state,
      &mut resize_gate,
      &mut agent_resume,
      &control,
    )?;
    closing |= outcome.closing;
    dirty |= outcome.dirty;
  }

  loop {
    // 1) 命令优先
    if let Some(command) = first_command.take() {
      let outcome = apply_command(
        command,
        &mut transport,
        &mut writer,
        &mut terminal,
        &mut state,
        &mut restore_hold,
        &mut scrollback_state,
        &mut resize_gate,
        &mut agent_resume,
        &control,
      )?;
      closing |= outcome.closing;
      dirty |= outcome.dirty;
    }
    while !closing {
      let Ok(command) = commands.try_recv() else {
        break;
      };
      let outcome = apply_command(
        command,
        &mut transport,
        &mut writer,
        &mut terminal,
        &mut state,
        &mut restore_hold,
        &mut scrollback_state,
        &mut resize_gate,
        &mut agent_resume,
        &control,
      )?;
      closing |= outcome.closing;
      dirty |= outcome.dirty;
    }
    // 1.5) 节流暂存的 resize 到点应用（Tick 唤醒回来或排空后的顺路检查）
    if let Some(geometry) = resize_gate.due(Instant::now()) {
      apply_resize(geometry, &mut transport, &mut terminal, &mut state, &mut restore_hold)?;
      dirty = true;
    }

    // 2) 输出合并：一轮内把待处理输出解析完，只发一帧。
    //    必须限时：持续刷屏时队列几乎不会空，无限排空会让帧节流检查永远轮不到。
    let drain_deadline = Instant::now() + DRAIN_BUDGET;
    let mut new_output = false;
    if let Some(event) = first_output.take() {
      let (closed, has_data) = absorb(
        event,
        &mut terminal,
        &mut agent_resume,
        &mut cwd_reports,
        &mut scrollback_state,
        &control,
      )?;
      output_closed |= closed;
      dirty |= has_data;
      new_output |= has_data;
    }
    loop {
      if Instant::now() >= drain_deadline {
        break;
      }
      let Ok(event) = output_rx.try_recv() else {
        break;
      };
      let (closed, has_data) = absorb(
        event,
        &mut terminal,
        &mut agent_resume,
        &mut cwd_reports,
        &mut scrollback_state,
        &control,
      )?;
      output_closed |= closed;
      dirty |= has_data;
      new_output |= has_data;
    }
    // 同步输出（2026，ADR-032）超时兜底：ESU 迟迟不来就强制结束、把缓冲回放进
    // 网格；否则程序崩溃在 BSU 之后，画面要冻结到 vte 的 2 MiB 缓冲攒满
    if terminal
      .sync_deadline()
      .is_some_and(|deadline| Instant::now() >= deadline)
    {
      terminal.stop_sync();
      dirty = true;
    }
    // 子进程首个输出字节到达：Armed 窗口关闭（ADR-049），暂存内容释放——
    // 此后再清屏重灌会毁掉真实输出。Pending 不受影响：它等的是尺寸信号，
    // 灌入时 fallback 期的输出随滚入技巧一起归档进历史。
    if new_output && matches!(restore_hold, Some(RestoreHold::Armed { .. })) {
      restore_hold = None;
    }
    // 回滚持久化（ADR-039）：空闲写回 + 工作目录采样。未灌入的恢复
    // 内容不得触发写盘（ADR-049）
    if let Some(state) = scrollback_state.as_mut() {
      if new_output {
        state.note_output();
      }
      state.tick(&terminal, &control, restore_poured(&restore_hold));
    }

    // 3) 核心请求：应答策略出动作（GLOSSARY「查询应答」），写入与上报在
    //    这里执行。应答必须按前台程序的输出顺序写回 PTY，否则 DA1/DSR
    //    之类查询会让程序等在超时上。
    let requests = terminal.take_requests();
    for action in plan_requests(requests, &terminal, state.cell_size, boot_title.as_deref()) {
      match action {
        RequestAction::Pty(bytes) => write_bytes(&mut writer, bytes.as_bytes())?,
        RequestAction::Control(event) => emit_control(&control, event),
      }
    }

    // 4) 到点发帧。通道满时保留这一帧，下个 tick 重试：既不重算，也不丢最后一帧
    if (dirty || pending_frame.is_some()) && last_frame.elapsed() >= FRAME_INTERVAL {
      let frame = match pending_frame.take() {
        Some(frame) => frame,
        None => {
          dirty = false;
          terminal.snapshot()
        }
      };
      match frames.try_send(frame) {
        Ok(()) => last_frame = Instant::now(),
        Err(TrySendError::Full(frame)) => pending_frame = Some(frame),
        Err(TrySendError::Closed(_)) => {
          // UI 已放掉收帧端，没人听 Exited：直接收尾
          return finish(
            &terminal,
            scrollback_state
              .as_ref()
              .map(|state| (state, restore_poured(&restore_hold))),
            output_rx,
            transport,
            writer,
            reader_thread,
          );
        }
      }
    }

    // 5) 终态：poll_exit 是唯一提问点（shell 终态与连接终态合一，ADR-005
    //    阶段 5），Exited 也只有这里的发射点；output_closed 是纯兜底——
    //    适配器还没报终态而输出流先关的极端情形。
    if closing {
      emit_control(
        &control,
        ControlEvent::Exited(SessionExit {
          description: "会话已关闭".into(),
          reason: ExitReason::Closed,
        }),
      );
      break;
    }
    // 连接终态优先报：断线、子进程退出这类原因比「输出流关闭」具体。
    // 报完立刻回收——SSH 下这里意味着 SFTP 句柄也失效了。
    if let Some(exit) = transport.poll_exit()? {
      emit_control(&control, ControlEvent::Exited(exit));
      return finish(
        &terminal,
        scrollback_state
          .as_ref()
          .map(|state| (state, restore_poured(&restore_hold))),
        output_rx,
        transport,
        writer,
        reader_thread,
      );
    }
    if output_closed {
      // 输出流 EOF 是 shell 退出后收尾的伴随现象：不能当断线，
      // 否则用户 exit 会触发自动重连
      emit_control(
        &control,
        ControlEvent::Exited(SessionExit {
          description: "Shell 输出流已关闭".into(),
          reason: ExitReason::ShellExit,
        }),
      );
      break;
    }

    // 6) 等待任一来源；有待发内容时启用补帧定时器，同步输出进行中还要按它的
    //    超时时刻醒来——否则空闲期没有任何定时器，超时检查永远轮不到
    let needs_tick = dirty || pending_frame.is_some();
    let sync_wait = terminal
      .sync_deadline()
      .map(|deadline| deadline.saturating_duration_since(Instant::now()));
    // 空闲写回/目录采样也要一个定时器：否则最后一段输出之后再无唤醒
    let scrollback_wait = scrollback_state.as_ref().and_then(|state| state.next_wakeup());
    // 节流暂存的 resize 到点即醒（ADR-052）：否则静默期满后没有任何唤醒源
    let resize_wait = resize_gate.next_wakeup(Instant::now());
    let tick_after = [
      needs_tick.then_some(FRAME_INTERVAL),
      sync_wait,
      scrollback_wait,
      resize_wait,
    ]
    .into_iter()
    .flatten()
    .min();
    let exit_signal = child_exit.as_ref();
    let wakeup = smol::block_on(smol::future::or(
      async { commands.recv().await.ok().map(Wakeup::Command) },
      async {
        smol::future::or(
          async { output_rx.recv().await.ok().map(Wakeup::Output) },
          smol::future::or(
            async {
              match tick_after {
                Some(delay) => {
                  smol::Timer::after(delay).await;
                  Some(Wakeup::Tick)
                }
                None => std::future::pending::<Option<Wakeup>>().await,
              }
            },
            async {
              match exit_signal {
                Some(signal) => {
                  let _ = signal.recv().await;
                  Some(Wakeup::ChildExit)
                }
                None => std::future::pending::<Option<Wakeup>>().await,
              }
            },
          ),
        )
        .await
      },
    ));

    match wakeup {
      Some(Wakeup::Command(command)) => first_command = Some(command),
      Some(Wakeup::Output(event)) => first_output = Some(event),
      Some(Wakeup::Tick) => {}
      // 单发信号只在子进程退出那刻到一次；醒来后主循环的终态轮询会接手
      Some(Wakeup::ChildExit) => child_exit = None,
      None => {
        closing = true;
        output_closed = true;
      }
    }
  }

  // Exited 已在 break 前发出（closing 与 output_closed 两条路径）
  finish(
    &terminal,
    scrollback_state
      .as_ref()
      .map(|state| (state, restore_poured(&restore_hold))),
    output_rx,
    transport,
    writer,
    reader_thread,
  )
}

/// Agent 恢复记录的工人侧状态（ADR-069）：扫描 7577、验 MAC、按会话编号
/// 归属落盘。记录只由 worker 写，应用负责按编号读取与孤儿清理；应用退出不删，
/// 用户显式丢弃/程序 clear/设置关闭才删。
struct AgentResumeState {
  scanner: OscScanner,
  token: Option<String>,
  path: Option<PathBuf>,
  shell_pid: Option<u32>,
  record: Option<AgentSessionRecord>,
  /// 同一 pid 的报告时间必须单调；防同一 token 内的旧报告覆盖新命令。
  last_time: HashMap<u32, u64>,
}

impl AgentResumeState {
  fn new(token: Option<String>, path: Option<PathBuf>, shell_pid: Option<u32>) -> Self {
    Self {
      scanner: program_resume::new_scanner(),
      token,
      path,
      shell_pid,
      record: None,
      last_time: HashMap::new(),
    }
  }

  /// 过滤一段 PTY 输出：返回可交给 VT 核心的字节，同时处理完整报告。没有
  /// token 的会话（WSL/SSH）原样借出，不扫描也不拷贝。
  fn filter<'a>(&mut self, bytes: Cow<'a, [u8]>, control: &Sender<ControlEvent>) -> Cow<'a, [u8]> {
    if self.token.is_none() {
      return bytes;
    }
    let scan = self.scanner.feed(&bytes);
    if scan.bodies.is_empty() {
      return Cow::Owned(scan.bytes);
    }
    let token = self.token.clone().expect("token 已在上方判空");
    let now = unix_now();
    for body in scan.bodies {
      match program_resume::verify(&body, &token, now) {
        Ok(report) => self.apply_report(report, now, control),
        Err(error) => log::debug!(target: "zhimaterm_session", "agent.resume_report_ignored reason={error:?}"),
      }
    }
    Cow::Owned(scan.bytes)
  }

  /// `now` 是终端接受报告的本地时间，写进记录的 `captured_at`；程序自报的
  /// `report.time` 只保证落在时间窗内，可能偏差到 60 秒，不用它记时间。
  fn apply_report(&mut self, report: program_resume::VerifiedReport, now: u64, control: &Sender<ControlEvent>) {
    if self.last_time.get(&report.pid).is_some_and(|last| report.time < *last) {
      return;
    }
    self.last_time.insert(report.pid, report.time);
    if !self.owned_pid(report.pid) {
      log::debug!(target: "zhimaterm_session", "agent.resume_report_ignored pid={} reason=not_descendant", report.pid);
      return;
    }
    match report.action {
      ReportAction::Clear => {
        if self.record.as_ref().is_some_and(|record| record.pid == report.pid) {
          self.clear(control);
        }
      }
      ReportAction::Set { argv, cwd } => {
        // 设置关闭时 path 为 None：报告不能只留在内存里再弹提示，否则
        // “关闭后停止记录”对 7577 不成立。
        let Some(path) = &self.path else {
          return;
        };
        let Some((tool, session_id)) = agent::infer_tool_and_session(&argv) else {
          log::debug!(target: "zhimaterm_session", "agent.resume_report_ignored reason=unknown_tool");
          return;
        };
        let cwd = cwd
          .or_else(|| zhimaterm_local::cwd::of_process(report.pid))
          .or_else(|| self.shell_pid.and_then(zhimaterm_local::cwd::of_process));
        let Some(cwd) = cwd.filter(|cwd| cwd.is_absolute()) else {
          log::debug!(target: "zhimaterm_session", "agent.resume_report_ignored reason=no_cwd");
          return;
        };
        let record = AgentSessionRecord::new(tool, Some(session_id), cwd, argv, now, report.pid);
        if let Err(error) = record.write_to(path) {
          log::warn!(target: "zhimaterm_session", "agent.record_write_failed error={error:#}");
          return;
        }
        self.record = Some(record.clone());
        emit_control(control, ControlEvent::AgentSession(Some(record)));
      }
    }
  }

  fn owned_pid(&self, pid: u32) -> bool {
    self
      .shell_pid
      .is_some_and(|shell| zhimaterm_local::probe::is_descendant_of(shell, pid).unwrap_or(false))
  }

  fn clear(&mut self, control: &Sender<ControlEvent>) {
    if let Some(path) = &self.path
      && let Err(error) = agent::remove_at(path)
    {
      log::warn!(target: "zhimaterm_session", "agent.record_remove_failed error={error:#}");
    }
    self.record = None;
    emit_control(control, ControlEvent::AgentSession(None));
  }

  fn discard(&mut self, expected: AgentRecordIdentity, control: &Sender<ControlEvent>) {
    let matches_live = self.record.as_ref().is_some_and(|record| record.identity() == expected);
    // 重启后 offer 来自磁盘，worker 内存里还没有本轮报告；此时仍要按 expected
    // 身份核对磁盘记录，否则「忽略」删不掉旧记录。
    let matches_disk = self.record.is_none()
      && self.path.as_ref().is_some_and(|path| {
        AgentSessionRecord::load_from(path)
          .ok()
          .flatten()
          .is_some_and(|record| record.identity() == expected)
      });
    if matches_live || matches_disk {
      self.clear(control);
    }
  }

  /// 运行中开关记录：关闭时删除本格文件并撤下 UI 状态；打开只换路径，
  /// 等下一次合法报告再落盘。
  fn set_path(&mut self, path: Option<PathBuf>, control: &Sender<ControlEvent>) {
    if path.is_none() {
      // 先删再清路径：`clear` 按持有的路径删文件，路径一旦提前置空就删不到
      if self.path.is_some() {
        self.clear(control);
        self.path = None;
      }
      return;
    }
    // 运行中重新打开记录：当前会话若已有报告，立即补写到新路径。
    if let (Some(record), Some(path)) = (&self.record, &path)
      && let Err(error) = record.write_to(path)
    {
      log::warn!(target: "zhimaterm_session", "agent.record_write_failed error={error:#}");
    }
    self.path = path;
  }
}

fn unix_now() -> u64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|duration| duration.as_secs())
    .unwrap_or(0)
}

/// OSC 7 的接收端（ADR-070）：集成未被关闭且是本地会话（含 WSL）时才持有
/// 扫描器；设置关闭时序列按未知 OSC 交给 VT 核心忽略。解析结果只保留当前
/// 存在的绝对目录；空路径/已删除目录不覆盖 PEB 结果。
struct CwdIntegrationState {
  scanner: Option<OscScanner>,
}

impl CwdIntegrationState {
  fn new(enabled: bool) -> Self {
    Self {
      scanner: enabled.then(super::osc7::new_scanner),
    }
  }

  /// 扫描器未启用时原样借出，不拷贝。
  fn filter<'a>(&mut self, bytes: Cow<'a, [u8]>) -> (Cow<'a, [u8]>, Vec<PathBuf>) {
    match self.scanner.as_mut() {
      Some(scanner) => {
        let (bytes, cwds) = super::osc7::scan(scanner, &bytes);
        let cwds = cwds.into_iter().filter(|path| path.is_dir()).collect();
        (Cow::Owned(bytes), cwds)
      }
      None => (bytes, Vec::new()),
    }
  }
}

/// 输出停下来这么久才写：连续刷屏期间不做无谓重写，命令结束后的提示符一定会触发。
const SCROLLBACK_IDLE: std::time::Duration = std::time::Duration::from_secs(2);
/// 工作目录采样间隔：macOS 上要起 lsof，只在有新输出后问，且最多这么频繁。
const CWD_SAMPLE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// 工作目录来源（ADR-039 §B、ADR-070）：宿主侧 PEB 采样与 shell 自报 OSC 7
/// 互斥，来源本身持有一切定时状态。OSC 7 一旦到达即永久接管，PEB 的
/// pending 与采样时刻随变体一起丢弃——不会出现「采样已停用、唤醒却还排着」
/// 的不可达定时器（那会让 worker 以 0 延时永久空转）。
enum CwdSource {
  /// 没有宿主进程可采样（未拿到 shell pid）
  Unavailable,
  /// 宿主 shell 尚未上报 OSC 7：有新输出后按间隔读一次进程 cwd
  Peb {
    pid: u32,
    last_sample: Instant,
    pending: bool,
  },
  /// shell 已上报 OSC 7：以它为准，不再采样
  Osc7,
}

/// 工作目录上报：当前值与来源状态。变化去重后经控制事件交给 UI（ADR-039）。
struct CwdTracking {
  source: CwdSource,
  current: Option<PathBuf>,
}

impl CwdTracking {
  fn new(shell_pid: Option<u32>) -> Self {
    let source = match shell_pid {
      Some(pid) => CwdSource::Peb {
        pid,
        // 启动时立刻允许采样一次：恢复出来的目录也要尽快反映到工作区
        last_sample: Instant::now()
          .checked_sub(CWD_SAMPLE_INTERVAL)
          .unwrap_or_else(Instant::now),
        // 启动输出（提示符）会触发第一次采样；即使没有输出也先采一次
        pending: true,
      },
      None => CwdSource::Unavailable,
    };
    Self { source, current: None }
  }

  /// 输出到达：只有 PEB 来源需要标记待采样；OSC 7 接管后不再有任何采样
  fn note_output(&mut self) {
    if let CwdSource::Peb { pending, .. } = &mut self.source {
      *pending = true;
    }
  }

  /// 下一次采样时刻；只有 PEB 来源会排定时器
  fn next_wakeup(&self) -> Option<Duration> {
    match &self.source {
      CwdSource::Peb {
        last_sample,
        pending: true,
        ..
      } => Some(CWD_SAMPLE_INTERVAL.saturating_sub(last_sample.elapsed())),
      _ => None,
    }
  }

  /// shell integration 上报的真实目录（ADR-070）：OSC 7 到达后以它为准，
  /// 停止 PEB 采样，避免 PowerShell 的启动目录把真实 cd 目录覆盖回去。
  fn report_osc7(&mut self, cwd: PathBuf, control: &Sender<ControlEvent>) {
    self.source = CwdSource::Osc7;
    self.publish(cwd, control);
  }

  /// 每轮调用：到点且有新输出时读一次 PEB；OSC 7 接管后是空操作
  fn tick(&mut self, now: Instant, control: &Sender<ControlEvent>) {
    let CwdSource::Peb {
      pid,
      last_sample,
      pending,
    } = &mut self.source
    else {
      return;
    };
    if !*pending || now.duration_since(*last_sample) < CWD_SAMPLE_INTERVAL {
      return;
    }
    *last_sample = now;
    *pending = false;
    if let Some(cwd) = zhimaterm_local::cwd::of_process(*pid) {
      self.publish(cwd, control);
    }
  }

  /// 目录变化才上报：相同目录不重复（工作区落盘跟随这次事件）
  fn publish(&mut self, cwd: PathBuf, control: &Sender<ControlEvent>) {
    if self.current.as_deref() == Some(cwd.as_path()) {
      return;
    }
    self.current = Some(cwd.clone());
    emit_control(control, ControlEvent::CwdChanged(cwd));
  }
}

/// 本地格的持久化状态（ADR-039）：空闲时把回滚写回文件，下次启动由新会话
/// 读回；工作目录顺带采样上报给 UI，随工作区落盘。两者共用一个状态但彼此
/// 独立——`path` 为 None 只停写盘，cwd 采样照常。
struct ScrollbackState {
  /// 回滚文件；None = 记录关闭（设置「关闭后恢复会话内容」关掉时）
  path: Option<std::path::PathBuf>,
  /// 保留窗口：跟随设置「滚动历史行数」，运行中改设置经 `SetParams` 同步
  max_lines: usize,
  generation: u64,
  saved_generation: u64,
  last_output: Instant,
  cwd: CwdTracking,
  /// 连续写失败期间只告警一次：回退每个空闲周期都会重试，逐次告警会在
  /// 磁盘持续不可写的场景里刷屏；写回成功即复位，下次失败重新告警
  persist_warned: bool,
}

impl ScrollbackState {
  fn new(path: Option<std::path::PathBuf>, shell_pid: Option<u32>, max_lines: usize) -> Self {
    Self {
      path,
      max_lines,
      generation: 0,
      saved_generation: 0,
      last_output: Instant::now(),
      cwd: CwdTracking::new(shell_pid),
      persist_warned: false,
    }
  }

  /// shell integration 上报的真实目录（ADR-070）：转交 cwd 状态机
  fn report_osc7(&mut self, cwd: PathBuf, control: &Sender<ControlEvent>) {
    self.cwd.report_osc7(cwd, control);
  }

  /// 运行中开关记录（设置「关闭后恢复会话内容」）：关掉时停写并删掉本格
  /// 文件——关闭态下这些内容不再有落点，留着会在重新打开后把旧内容复活。
  /// 打开时从下一次空闲写回起按新路径写当前回滚。
  fn set_path(&mut self, path: Option<std::path::PathBuf>) {
    if path.is_none()
      && let Some(old) = self.path.take()
    {
      scrollback::remove(&old);
    }
    self.path = path;
  }

  /// 下一次需要醒来的等待：回滚待写或工作目录待采样。空闲期没有别的
  /// 定时器，不把它并进等待集合，2 秒空闲写回与目录采样永远不会发生。
  fn next_wakeup(&self) -> Option<std::time::Duration> {
    let scrollback = (self.path.is_some() && self.generation != self.saved_generation)
      .then(|| SCROLLBACK_IDLE.saturating_sub(self.last_output.elapsed()));
    [scrollback, self.cwd.next_wakeup()].into_iter().flatten().min()
  }

  /// 有新输出：回滚需要重写，工作目录也可能变了
  fn note_output(&mut self) {
    self.generation += 1;
    self.last_output = Instant::now();
    self.cwd.note_output();
  }

  /// 每轮调用：空闲写回 + 定期采样工作目录。`persist_allowed` 为假时
  /// 跳过写盘（ADR-049：未灌入恢复内容的模型不能覆盖回滚文件）。
  fn tick(&mut self, terminal: &TerminalModel, control: &Sender<ControlEvent>, persist_allowed: bool) {
    let now = Instant::now();
    if let Some(path) = &self.path
      && self.generation != self.saved_generation
      && now.duration_since(self.last_output) >= SCROLLBACK_IDLE
    {
      // 尽力而为的旁路：写失败或门控未开（ADR-049）都保留上一份文件，
      // 退避一个空闲周期再试，避免 next_wakeup 返回 0 空转
      let attempted = persist_allowed.then(|| scrollback::persist(path, terminal, self.max_lines));
      match attempted {
        Some(Ok(())) => {
          self.saved_generation = self.generation;
          self.persist_warned = false;
        }
        // 门控未开不是失败；写失败曾无声退避、回滚丢失无从排查——进入
        // 失败段只告警一次（见 persist_warned），io 错误文本足以定位，
        // 路径不进日志（ADR-075 修订段）
        Some(Err(error)) => {
          if !self.persist_warned {
            log::warn!(target: "zhimaterm_session", "scrollback.persist_failed error={error:#}");
            self.persist_warned = true;
          }
          self.last_output = Instant::now();
        }
        // 未灌入恢复内容的模型不能覆盖回滚文件（ADR-049）：不写也不告警
        None => {}
      }
    }
    self.cwd.tick(now, control);
  }
}

/// 把一次 reader 事件喂给终端，返回（数据流是否结束，是否有新内容）。
/// OSC 7577 与 OSC 7 都在进 VT 核心前被剥掉：前者是旁路信号，不参与网格
/// 渲染；后者解析出的目录交给回滚状态上报（本地格才有该状态）。
fn absorb(
  event: ReaderEvent,
  terminal: &mut TerminalModel,
  agent_resume: &mut AgentResumeState,
  cwd_reports: &mut CwdIntegrationState,
  scrollback: &mut Option<ScrollbackState>,
  control: &Sender<ControlEvent>,
) -> Result<(bool, bool)> {
  match event {
    ReaderEvent::Data(bytes) => {
      let bytes = agent_resume.filter(Cow::Borrowed(&bytes), control);
      let (bytes, cwds) = cwd_reports.filter(bytes);
      if let Some(state) = scrollback.as_mut() {
        for cwd in cwds {
          state.report_osc7(cwd, control);
        }
      }
      if bytes.is_empty() {
        return Ok((false, false));
      }
      terminal.advance(&bytes);
      Ok((false, true))
    }
    ReaderEvent::Eof => Ok((true, false)),
    ReaderEvent::Failed(error) => Err(error).context("读取 PTY 输出失败"),
  }
}

/// 命令处理结果：是否需要关闭会话、界面是否需要重画。
struct CommandOutcome {
  closing: bool,
  dirty: bool,
}

/// 会话的全部可变状态都经这里传递；参数位超过 clippy 默认阈值，按本仓库
/// 既有取舍放行（同 `TerminalView::new`）。
#[allow(clippy::too_many_arguments)]
fn apply_command(
  command: SessionCommand,
  transport: &mut Transport,
  writer: &mut Option<Box<dyn Write + Send>>,
  terminal: &mut TerminalModel,
  state: &mut SessionState,
  restore_hold: &mut Option<RestoreHold>,
  scrollback: &mut Option<ScrollbackState>,
  resize_gate: &mut ResizeGate,
  agent_resume: &mut AgentResumeState,
  control: &Sender<ControlEvent>,
) -> Result<CommandOutcome> {
  match command {
    SessionCommand::Key(key) => {
      let Some(bytes) = terminal.encode_key(&key) else {
        return Ok(CommandOutcome {
          closing: false,
          dirty: false,
        });
      };
      write_bytes(writer, &bytes)?;
      Ok(CommandOutcome {
        closing: false,
        dirty: follow_output(terminal),
      })
    }
    SessionCommand::Focus(focused) => {
      if let Some(bytes) = terminal.encode_focus(focused) {
        write_bytes(writer, &bytes)?;
      }
      Ok(CommandOutcome {
        closing: false,
        dirty: false,
      })
    }
    // 连接阶段的信任回复在连接完成后才到（例如用户先点了信任又立刻回车）：
    // 决策已经生效，这里没有后续动作
    SessionCommand::TrustHost { .. } => Ok(CommandOutcome {
      closing: false,
      dirty: false,
    }),
    SessionCommand::Input(text) => {
      write_bytes(writer, text.as_bytes())?;
      Ok(CommandOutcome {
        closing: false,
        dirty: follow_output(terminal),
      })
    }
    SessionCommand::Paste(text) => {
      let bytes = terminal.encode_paste(&text);
      write_bytes(writer, &bytes)?;
      Ok(CommandOutcome {
        closing: false,
        dirty: follow_output(terminal),
      })
    }
    SessionCommand::Mouse(gesture) => {
      // 归属裁决在模型（dispatch_mouse）：上报优先级、备用屏滚轮转方向键、
      // 本地选区的顺序是终端语义；worker 只负责写字节或跑本地选区状态机
      match terminal.dispatch_mouse(&gesture) {
        MouseDispatch::Program(bytes) => {
          if !bytes.is_empty() {
            write_bytes(writer, &bytes)?;
          }
          Ok(CommandOutcome {
            closing: false,
            dirty: false,
          })
        }
        MouseDispatch::Local => Ok(CommandOutcome {
          closing: false,
          dirty: apply_local_mouse(&gesture, terminal, state),
        }),
      }
    }
    // 搜索在 shell 结束后仍要处理：用户还要翻最后的输出（与复制同理）
    SessionCommand::Search {
      pattern,
      regex,
      direction,
    } => {
      let outcome = terminal.search(&pattern, regex, direction);
      emit_control(control, ControlEvent::SearchResult(outcome));
      Ok(CommandOutcome {
        closing: false,
        dirty: true,
      })
    }
    SessionCommand::ClearSearch => {
      terminal.clear_search();
      Ok(CommandOutcome {
        closing: false,
        dirty: true,
      })
    }
    SessionCommand::SetTheme(scheme) => {
      terminal.set_scheme(scheme);
      Ok(CommandOutcome {
        closing: false,
        dirty: true,
      })
    }
    SessionCommand::SetParams(params) => {
      terminal.set_option_as_alt(params.option_as_alt);
      // 历史调整会改网格（截断）也改底栏数值：全量置脏，下一帧快照随之更新
      terminal.set_scrolling_history(params.scrolling_history);
      // 回滚保留窗口跟随同一个设置（ADR-039 2026-11-25 修订）：调小后下一次
      // 空闲写回就按新窗口截断，调大后写得更远
      if let Some(state) = scrollback.as_mut() {
        state.max_lines = params.scrolling_history;
      }
      Ok(CommandOutcome {
        closing: false,
        dirty: true,
      })
    }
    // 运行中开关回滚（ADR-039）：只动写盘路径，不动网格
    SessionCommand::SetScrollback(path) => {
      if let Some(state) = scrollback.as_mut() {
        state.set_path(path);
      }
      Ok(CommandOutcome {
        closing: false,
        dirty: false,
      })
    }
    // 运行中增删转发（ADR-038）：建立结果经转发事件流回报
    SessionCommand::AddForward(rule) => {
      let id = rule.id;
      if let Err(error) = transport.add_forward(rule) {
        // 同步失败（本地会话没有转发对端）不能让一条规则杀死会话：
        // 接一条一次性事件流上报 ListenFailed——id 对不上 UI 已知
        // 条目时是 no-op，事件消费完通道即关
        let (sender, receiver) = smol::channel::bounded(1);
        let _ = smol::block_on(sender.send(ForwardEvent::ListenFailed {
          rule: id,
          reason: format!("{error:#}"),
        }));
        drop(sender);
        emit_control(control, ControlEvent::ForwardReady(ForwardEvents(receiver)));
      }
      Ok(CommandOutcome {
        closing: false,
        dirty: false,
      })
    }
    SessionCommand::RemoveForward(id) => {
      transport.remove_forward(id)?;
      Ok(CommandOutcome {
        closing: false,
        dirty: false,
      })
    }
    SessionCommand::CopySelection => {
      let text = terminal.selection_text();
      emit_control(control, ControlEvent::SelectionCopied(text));
      Ok(CommandOutcome {
        closing: false,
        dirty: false,
      })
    }
    SessionCommand::Resize {
      columns,
      lines,
      cell_width,
      cell_height,
    } => {
      // 尾沿节流（ADR-052）：立即应用或暂存最新值，副作用统一在
      // apply_resize——一串中间尺寸只做一次 reflow 与一次 SIGWINCH
      let applied = resize_gate.offer((columns, lines, (cell_width, cell_height)), Instant::now());
      match applied {
        Some(geometry) => {
          apply_resize(geometry, transport, terminal, state, restore_hold)?;
          Ok(CommandOutcome {
            closing: false,
            dirty: true,
          })
        }
        None => Ok(CommandOutcome {
          closing: false,
          dirty: false,
        }),
      }
    }
    // 连接期密码询问的答复只在连接等待循环里被消费（UiAsks）；会话建立
    // 后再收到（UI 迟到的应答）无处可去，忽略
    SessionCommand::AnswerPassword { .. } => Ok(CommandOutcome {
      closing: false,
      dirty: false,
    }),
    // 恢复 Agent 会话（ADR-069）：只写固定模板，不接受记录里的任意字符串。
    SessionCommand::ResumeAgent(record) => {
      let Some(input) = resume_input(&record) else {
        log::warn!(target: "zhimaterm_session", "agent.resume_rejected reason=not_normalized");
        return Ok(CommandOutcome {
          closing: false,
          dirty: false,
        });
      };
      write_bytes(writer, &input)?;
      Ok(CommandOutcome {
        closing: false,
        dirty: true,
      })
    }
    SessionCommand::DiscardAgent(expected) => {
      agent_resume.discard(expected, control);
      Ok(CommandOutcome {
        closing: false,
        dirty: false,
      })
    }
    SessionCommand::SetAgentRecord(path) => {
      agent_resume.set_path(path, control);
      Ok(CommandOutcome {
        closing: false,
        dirty: false,
      })
    }
    SessionCommand::Close => {
      writer.take();
      Ok(CommandOutcome {
        closing: true,
        dirty: false,
      })
    }
  }
}

/// 程序没接管鼠标时的本地语义：按下开始选区（语义按点击次数与修饰键），
/// 拖动扩展，松开收尾，滚轮滚动视口。返回值表示界面是否需要重画。
fn apply_local_mouse(gesture: &MouseGesture, terminal: &mut TerminalModel, state: &mut SessionState) -> bool {
  match gesture.action {
    MouseAction::Press {
      button: MouseButton::Left,
      click_count,
    } => {
      // Alt 拖动是矩形块选，与点击次数无关
      let kind = if gesture.modifiers.alt {
        SelectionKind::Block
      } else {
        SelectionKind::from_click_count(click_count)
      };
      terminal.begin_selection(gesture.column, gesture.row, gesture.side, kind);
      state.selecting = true;
      true
    }
    // 中键与右键在本地没有语义（程序接管时走上面的上报分支）
    MouseAction::Press { .. } => false,
    MouseAction::Motion(_) => {
      if !state.selecting {
        return false;
      }
      terminal.extend_selection(gesture.column, gesture.row, gesture.side);
      true
    }
    MouseAction::Release(MouseButton::Left) => {
      if !state.selecting {
        return false;
      }
      state.selecting = false;
      // 单击（没有拖出范围）由这里清掉单格残留高亮；拖出范围则保留选区
      terminal.finish_selection()
    }
    // 中键与右键的松开同样没有本地语义（ADR-063：右键回归鼠标上报后，
    // 右键松开不能把进行中的左键拖选提前结束）
    MouseAction::Release(_) => false,
    MouseAction::Wheel(direction, count) => {
      let lines = match direction {
        WheelDirection::Up => count,
        WheelDirection::Down => -count,
        WheelDirection::Left | WheelDirection::Right => 0,
      };
      if lines == 0 {
        return false;
      }
      let before = terminal.display_offset();
      terminal.scroll(lines);
      terminal.display_offset() != before
    }
  }
}

fn write_bytes(writer: &mut Option<Box<dyn Write + Send>>, bytes: &[u8]) -> Result<()> {
  if let Some(writer) = writer.as_mut() {
    writer.write_all(bytes).context("写入本地 PTY 失败")?;
    writer.flush().context("刷新本地 PTY 输入失败")?;
  }
  Ok(())
}

/// 恢复命令写进 PTY 的那一行（ADR-069）：只接受记录折算出的固定模板，Enter
/// 用 CR。命令走 PTY 输入而不是另起进程，保留交互式 shell 的环境与作业控制；
/// 折算不出模板（带自定义参数、可疑 id）的记录不写任何字节。
fn resume_input(record: &AgentSessionRecord) -> Option<Vec<u8>> {
  let argv = record.simple_resume_command()?;
  let mut input = argv.join(" ").into_bytes();
  input.push(b'\r');
  Some(input)
}

/// CSI 14t（文本区像素尺寸）的应答：`\x1b[4;{height};{width}t`，高在前、
/// 按格×行列（xterm 规格）。格像素由 Resize 命令记账，应答字节在此单点
/// 拼装（颜色应答已归各后端原生产生，ADR-060 步骤 1c）。
fn text_area_size_reply(size: WindowSize) -> String {
  let height = u32::from(size.cell_height) * size.lines as u32;
  let width = u32::from(size.cell_width) * size.columns as u32;
  format!("\x1b[4;{height};{width}t")
}

/// 请求应答策略的动作面：写回 PTY 的应答（含程序要的字节直通）或交给 UI
/// 的控制事件。返回序即写入序。
enum RequestAction {
  Pty(String),
  Control(ControlEvent),
}

/// 核心请求的分派（GLOSSARY「查询应答」）：纯决策无头可测——喂 `TermRequest`
/// 变体断言动作。查询应答按请求序产出：应答字节由各后端原生产生、经
/// `PtyWrite` 直写，CSI 14t 在 [`text_area_size_reply`] 单点拼装；鼠标指针
/// 形状按程序是否接管鼠标折算。`boot_title` 是 ConPTY 的开机标题（见
/// transport::local），等值的 OSC 标题降级为重置。
fn plan_requests(
  requests: Vec<TermRequest>,
  terminal: &TerminalModel,
  cell_size: (u16, u16),
  boot_title: Option<&str>,
) -> Vec<RequestAction> {
  requests
    .into_iter()
    .map(|request| match request {
      TermRequest::PtyWrite(text) => RequestAction::Pty(text),
      TermRequest::Title(title) => {
        // conhost 把控制台标题初始化为 spawn 的 exe 路径并经 OSC 0 原样
        // 上报：那是基础设施默认值而非前台程序设置的标题，按「OSC 标题」
        // 优先级上报会遮住工作目录标题（ADR-053）。等值降级为重置；程序
        // 显式设回同一串（vim 还原进入前标题）同此语义。
        if boot_title.is_some_and(|boot| title.trim() == boot) {
          RequestAction::Control(ControlEvent::Title(String::new()))
        } else {
          RequestAction::Control(ControlEvent::Title(title))
        }
      }
      TermRequest::ResetTitle => RequestAction::Control(ControlEvent::Title(String::new())),
      TermRequest::Bell => RequestAction::Control(ControlEvent::Bell),
      TermRequest::ClipboardStore(text) => RequestAction::Control(ControlEvent::ClipboardStore(text)),
      TermRequest::TextAreaSizeRequest => {
        let (columns, lines) = terminal.size();
        RequestAction::Pty(text_area_size_reply(WindowSize {
          lines,
          columns,
          cell_width: cell_size.0,
          cell_height: cell_size.1,
        }))
      }
      // 程序接管鼠标后指针用箭头，否则提示可以选择文本
      TermRequest::MouseCursorDirty => RequestAction::Control(ControlEvent::Pointer(if terminal.wants_mouse() {
        PointerShape::Arrow
      } else {
        PointerShape::Text
      })),
    })
    .collect()
}

/// 用户产生输入时回到最新输出；回看历史期间输入必须先把视口拉回底部，
/// 否则新输出会落在看不见的位置。
fn follow_output(terminal: &mut TerminalModel) -> bool {
  if terminal.display_offset() == 0 {
    return false;
  }
  terminal.scroll_to_bottom();
  true
}

/// 收尾单点（主循环的三条出口共用）：回滚落盘，最后按关闭顺序回收（放掉
/// 收帧通道让卡在背压里的读线程立刻退出）。
/// Exited 的发射留在各出口——要不要发、发什么原因只有到达路径知道。
/// `scrollback_exit` 是（回滚状态, 写盘许可）对，许可语义同 `ScrollbackState::tick`
/// （ADR-049：未灌入恢复内容的模型不能覆盖回滚文件）。
fn finish(
  terminal: &TerminalModel,
  scrollback_exit: Option<(&ScrollbackState, bool)>,
  output_rx: Receiver<ReaderEvent>,
  transport: Transport,
  writer: Option<Box<dyn Write + Send>>,
  reader_thread: thread::JoinHandle<()>,
) -> Result<()> {
  if let Some((state, allowed)) = scrollback_exit
    && allowed
    && let Some(path) = &state.path
  {
    // 收尾的最后机会：这写失败，本次会话的回滚就真的丢了，必须留痕
    if let Err(error) = scrollback::persist(path, terminal, state.max_lines) {
      log::warn!(target: "zhimaterm_session", "scrollback.persist_failed error={error:#}");
    }
  }
  shutdown(output_rx, transport, writer, reader_thread)
}

/// 关闭顺序：先断开输出（读线程若正卡在背压里立刻退出，回收才不会等死），
/// 再断开输入（读端才会收到流结束），再回收传输层资源，最后等读线程退出。
fn shutdown(
  output_rx: Receiver<ReaderEvent>,
  transport: Transport,
  writer: Option<Box<dyn Write + Send>>,
  reader_thread: thread::JoinHandle<()>,
) -> Result<()> {
  drop(output_rx);
  drop(writer);
  transport.control().shutdown();
  join_with_deadline(reader_thread, SHUTDOWN_STEP_TIMEOUT);
  Ok(())
}

/// 等待线程退出，超过上限就放弃并 detach：卡住的读线程不应反过来阻塞会话收尾。
fn join_with_deadline(handle: thread::JoinHandle<()>, timeout: Duration) {
  let deadline = Instant::now() + timeout;
  while !handle.is_finished() {
    if Instant::now() >= deadline {
      // 放弃等待 = 让线程游离到进程退出：留下痕迹，收尾方的账才能对上
      log::warn!(target: "zhimaterm_session", "reader.join_timeout");
      return;
    }
    thread::sleep(Duration::from_millis(10));
  }
  let _ = handle.join();
}

/// 连接期向 UI 的询问通道（ADR-002 信任确认、ADR-048 修订临时密码）：等待
/// 答复期间 UI 仍可能报尺寸或关闭会话，这些命令不能丢——尺寸要留给连接
/// 完成后使用，关闭视作取消。
struct UiAsks<'a> {
  commands: &'a Receiver<SessionCommand>,
  control: &'a Sender<ControlEvent>,
  pending_resize: &'a mut Option<(usize, usize, (u16, u16))>,
}

impl transport::ConnectAsks for UiAsks<'_> {
  /// 未知主机密钥：把请求发给 UI，等它回话。
  fn trust(&mut self, request: transport::ssh::TrustRequest) -> Result<bool> {
    emit_control(self.control, ControlEvent::TrustRequired(request));
    loop {
      let Some(command) = smol::block_on(self.commands.recv()).ok() else {
        return Ok(false);
      };
      match command {
        SessionCommand::TrustHost { accept } => return Ok(accept),
        SessionCommand::Resize {
          columns,
          lines,
          cell_width,
          cell_height,
        } => *self.pending_resize = Some((columns, lines, (cell_width, cell_height))),
        SessionCommand::Close => return Ok(false),
        // 连接还没建立：按键、粘贴、鼠标都无处可去，直接忽略
        _ => continue,
      }
    }
  }

  /// 临时密码（只用于本次认证，不落盘）：取消即 None；等待语义与信任确认
  /// 一致。`account`（询问所属身份）原样随事件带给 UI，供它取同身份的
  /// 已存凭据自动应答。
  fn password(&mut self, account: &transport::PasswordAccount) -> Result<Option<String>> {
    emit_control(self.control, ControlEvent::PasswordRequired(account.clone()));
    loop {
      let Some(command) = smol::block_on(self.commands.recv()).ok() else {
        return Ok(None);
      };
      match command {
        SessionCommand::AnswerPassword { password } => return Ok(password),
        SessionCommand::Resize {
          columns,
          lines,
          cell_width,
          cell_height,
        } => *self.pending_resize = Some((columns, lines, (cell_width, cell_height))),
        SessionCommand::Close => return Ok(None),
        _ => continue,
      }
    }
  }
}

enum ReaderEvent {
  Data(Vec<u8>),
  Eof,
  Failed(std::io::Error),
}

/// 读线程：阻塞读 PTY，交给 worker。发送用阻塞式，队列满时让内核缓冲背压。
fn spawn_reader(mut reader: Box<dyn Read + Send>, output: Sender<ReaderEvent>) -> thread::JoinHandle<()> {
  thread::Builder::new()
    .name("zhimaterm-pty-reader".into())
    .spawn(move || {
      let mut buffer = [0u8; 8192];
      loop {
        match reader.read(&mut buffer) {
          Ok(0) => {
            let _ = output.send_blocking(ReaderEvent::Eof);
            return;
          }
          Ok(count) => {
            if output
              .send_blocking(ReaderEvent::Data(buffer[..count].to_vec()))
              .is_err()
            {
              return;
            }
          }
          Err(error) if error.kind() == ErrorKind::Interrupted => continue,
          Err(error) => {
            let _ = output.send_blocking(ReaderEvent::Failed(error));
            return;
          }
        }
      }
    })
    .expect("创建 PTY reader 线程失败")
}

/// 控制事件（启动、退出、失败、复制结果）必须送达。送达失败意味着 UI 侧
/// 已经不在（一次会话的生命周期之外），事件就此消失——这本身要留痕，
/// 绝不能无声吞掉。
pub(super) fn emit_control(control: &Sender<ControlEvent>, event: ControlEvent) {
  if smol::block_on(control.send(event)).is_err() {
    log::warn!(target: "zhimaterm_session", "control.event_dropped");
  }
}

#[cfg(test)]
mod tests {
  use super::join_with_deadline;
  use super::text_area_size_reply;
  use super::wait_startup_size;
  use super::{CWD_SAMPLE_INTERVAL, CwdSource};
  use super::{RESIZE_QUIET, ResizeGate, RestoreHold, SCROLLBACK_IDLE, ScrollbackState, advance_restore_hold};
  use super::{RequestAction, SessionState, apply_local_mouse, new_terminal, plan_requests, restore_poured};
  use crate::{ControlEvent, PointerShape, SessionCommand, StartupSize};
  use smol::channel::bounded;
  use std::borrow::Cow;
  use std::sync::mpsc;
  use std::time::{Duration, Instant};
  use zhimaterm_base::input::{CellSide, GestureModifiers, MouseAction, MouseButton, MouseGesture};
  use zhimaterm_terminal::backend::BackendKind;
  use zhimaterm_terminal::{StoredLine, StoredRun, StoredStyle, TermRequest, TerminalModel, WindowSize};

  fn resize(columns: usize, lines: usize) -> SessionCommand {
    SessionCommand::Resize {
      columns,
      lines,
      cell_width: 8,
      cell_height: 16,
    }
  }

  /// 启动几何整体落到核心（ADR-065 修订 1）：任何 resize 之前，像素应答与
  /// 图像放置就按启动时的格像素算——只按行列建模型会让新会话在窗口变化前
  /// 答 0×0、不显示图像。
  #[test]
  fn startup_geometry_reaches_the_core_before_any_resize() {
    let mut terminal = new_terminal(BackendKind::Ghostty, (80, 24, (10, 20)), 200);
    // CSI 14t（文本区像素尺寸）由 ghostty 核心自答：24 行 × 20px、80 列 × 10px。
    // 图像协议启用时核心按扩展形态 `4;高;宽` 应答（上游原样口径）
    terminal.advance(b"\x1b[14t");
    assert_eq!(
      terminal.take_requests(),
      [TermRequest::PtyWrite("\x1b[4;480;800t".into())]
    );
    if terminal.image_protocol_enabled() {
      terminal.advance(b"\x1b_Ga=T,f=32,s=2,v=2,i=1;/wAA/wD/AP8AAP///////w==\x1b\\");
      assert_eq!(terminal.snapshot().images.len(), 1, "启动后、未 resize 即应放置图像");
    }
  }

  /// 节流决策核（ADR-052）：首条命令无前置应用，立即交出；没有暂存值时
  /// 不参与等待集合。
  #[test]
  fn resize_gate_applies_the_first_command_immediately() {
    let now = Instant::now();
    let mut gate = ResizeGate::new();
    assert_eq!(gate.offer((80, 24, (8, 16)), now), Some((80, 24, (8, 16))));
    assert!(gate.next_wakeup(now).is_none(), "没有暂存就没有唤醒");
  }

  /// 节流决策核：静默期内只暂存最新值，到点交出最后一条并重置窗口。
  #[test]
  fn resize_gate_stashes_only_the_latest_within_the_quiet_window() {
    let base = Instant::now();
    let mut gate = ResizeGate::new();
    assert!(gate.offer((80, 24, (8, 16)), base).is_some());
    assert!(
      gate
        .offer((100, 30, (8, 16)), base + Duration::from_millis(10))
        .is_none()
    );
    assert!(
      gate
        .offer((120, 40, (8, 16)), base + Duration::from_millis(20))
        .is_none()
    );
    assert!(gate.due(base + Duration::from_millis(30)).is_none(), "静默期内不交出");
    assert_eq!(
      gate.due(base + RESIZE_QUIET),
      Some((120, 40, (8, 16))),
      "到点交出暂存的最新值"
    );
    // 交出即重置窗口：紧随其后的命令重新进暂存
    assert!(
      gate
        .offer((90, 25, (8, 16)), base + RESIZE_QUIET + Duration::from_millis(5))
        .is_none()
    );
  }

  /// 节流决策核：拖拽形态（每 16ms 一条命令）按 ≥ 静默期的节奏应用最新值，
  /// 命令流停止后最迟一个静默期收敛——期间内容持续跟进而不是冻结到松手。
  #[test]
  fn resize_gate_applies_continuous_streams_at_quiet_cadence() {
    let base = Instant::now();
    let frame = Duration::from_millis(16);
    let mut gate = ResizeGate::new();
    let mut applied: Vec<u64> = Vec::new();
    for index in 0..10u64 {
      let now = base + frame * index as u32;
      if gate.offer((190 + index as usize, 50, (8, 16)), now).is_some() {
        applied.push(index);
      }
      if gate.due(now).is_some() {
        applied.push(index);
      }
    }
    // 应用时刻（0、64ms、128ms，帧序 0/4/8）间隔不小于静默期
    assert_eq!(applied, vec![0, 4, 8], "应用节奏应由静默期决定");
    // 停止后：最后一条暂存值在 ≤ 静默期内交出
    assert!(gate.due(base + frame * 9 + RESIZE_QUIET).is_some());
  }

  #[test]
  fn text_area_size_reply_is_height_first_in_cells_times_extent() {
    // 与替换前（单 alacritty 核心时代）的格式逐位一致（xterm 规格：高在前、格×行列）
    assert_eq!(
      text_area_size_reply(WindowSize {
        lines: 24,
        columns: 80,
        cell_width: 9,
        cell_height: 18,
      }),
      "\x1b[4;432;720t"
    );
  }

  /// 请求分派矩阵（GLOSSARY「查询应答」）：应答进 Pty（含直通），界面事件
  /// 进 Control；CSI 14t 高在前；颜色应答不走 worker（各后端原生直写 PTY，
  /// ADR-060 步骤 1c）；鼠标形状按程序是否接管鼠标折算。
  #[test]
  fn plan_requests_routes_each_variant_in_order() {
    let mut terminal = TerminalModel::with_backend(BackendKind::default(), 80, 24, 200);
    // 鼠标上报关闭（默认）：指针提示可选文本
    let actions = plan_requests(
      vec![
        TermRequest::PtyWrite("\x1b[?6c".into()),
        TermRequest::Title("vim".into()),
        TermRequest::ResetTitle,
        TermRequest::Bell,
        TermRequest::ClipboardStore("copied".into()),
        TermRequest::TextAreaSizeRequest,
        TermRequest::MouseCursorDirty,
      ],
      &terminal,
      (8, 16),
      None,
    );
    let mut actions = actions.into_iter();
    assert!(matches!(actions.next(), Some(RequestAction::Pty(text)) if text == "\x1b[?6c"));
    assert!(matches!(actions.next(), Some(RequestAction::Control(ControlEvent::Title(title))) if title == "vim"));
    assert!(matches!(actions.next(), Some(RequestAction::Control(ControlEvent::Title(title))) if title.is_empty()));
    assert!(matches!(
      actions.next(),
      Some(RequestAction::Control(ControlEvent::Bell))
    ));
    assert!(
      matches!(actions.next(), Some(RequestAction::Control(ControlEvent::ClipboardStore(text))) if text == "copied")
    );
    // CSI 14t：80 列 × 8 宽、24 行 × 16 高
    assert!(matches!(actions.next(), Some(RequestAction::Pty(reply)) if reply == "\x1b[4;384;640t"));
    assert!(matches!(
      actions.next(),
      Some(RequestAction::Control(ControlEvent::Pointer(PointerShape::Text)))
    ));

    // 程序接管鼠标：指针换箭头
    terminal.advance(b"\x1b[?1000h");
    let actions = plan_requests(vec![TermRequest::MouseCursorDirty], &terminal, (8, 16), None);
    assert!(matches!(
      actions.first(),
      Some(RequestAction::Control(ControlEvent::Pointer(PointerShape::Arrow)))
    ));
  }

  /// ConPTY 开机标题过滤（ADR-053）：等值（含首尾空白）降级为重置——conhost
  /// 把控制台标题初始化为 spawn 的 exe 路径并经 OSC 0 上报，是基础设施默认值
  /// 而非前台程序设置的标题；程序显式设回同一串（vim 还原进入前标题）同此。
  /// 其余标题原样透传，无开机标题的平台（Unix/WSL/SSH）行为不变。
  #[test]
  fn plan_requests_filters_boot_title_to_reset() {
    let terminal = TerminalModel::with_backend(BackendKind::default(), 80, 24, 200);
    let boot = r"C:\Windows\System32\cmd.exe";

    let actions = plan_requests(
      vec![
        TermRequest::Title(boot.into()),
        TermRequest::Title(format!("  {boot}  ")),
        TermRequest::Title("vim".into()),
        TermRequest::ResetTitle,
      ],
      &terminal,
      (8, 16),
      Some(boot),
    );
    let titles: Vec<String> = actions
      .into_iter()
      .filter_map(|action| match action {
        RequestAction::Control(ControlEvent::Title(title)) => Some(title),
        _ => None,
      })
      .collect();
    assert_eq!(titles, vec![String::new(), String::new(), "vim".into(), String::new()]);

    // 无开机标题的平台：同样的串原样透传
    let actions = plan_requests(vec![TermRequest::Title(boot.into())], &terminal, (8, 16), None);
    assert!(matches!(
        actions.first(),
        Some(RequestAction::Control(ControlEvent::Title(title))) if title == boot
    ));
  }

  #[test]
  fn join_with_deadline_gives_up_on_a_stuck_reader() {
    let (release, wait) = mpsc::channel();
    let handle = std::thread::spawn(move || {
      let _ = wait.recv();
    });
    let started = Instant::now();
    join_with_deadline(handle, Duration::from_millis(20));
    assert!(started.elapsed() < Duration::from_secs(1), "卡住的读线程不能阻塞收尾");
    let _ = release.send(());
  }

  /// 首个 Resize 定尺寸；同帧连发的多条取最后一条；非 Resize 命令不丢，
  /// 按序带回给主循环（主题等设置早于首帧 Resize 发出）。
  #[test]
  fn first_resize_sets_size_and_other_commands_are_deferred_in_order() {
    let (tx, rx) = bounded(16);
    tx.try_send(SessionCommand::Focus(true)).unwrap();
    tx.try_send(resize(96, 30)).unwrap();
    tx.try_send(resize(120, 40)).unwrap();

    let startup = wait_startup_size(
      &rx,
      StartupSize::AwaitLayout { fallback: (50, 20) },
      Duration::from_secs(1),
    )
    .expect("有 Resize 就绪时不应兜底");
    assert_eq!((startup.columns, startup.lines), (120, 40));
    assert_eq!(startup.cell_size, (8, 16));
    assert!(
      matches!(startup.deferred.as_slice(), [SessionCommand::Focus(true)]),
      "非 Resize 命令应按序带回：{:?}",
      startup.deferred.iter().map(std::mem::discriminant).collect::<Vec<_>>()
    );
  }

  /// 到点兜底是 layout 异常路径的恢复边界：拿 fallback 开工，积压命令带回。
  #[test]
  fn timeout_falls_back_to_the_requested_size() {
    let (tx, rx) = bounded(16);
    tx.try_send(SessionCommand::Focus(false)).unwrap();

    let startup = wait_startup_size(
      &rx,
      StartupSize::AwaitLayout { fallback: (50, 20) },
      Duration::from_millis(5),
    )
    .expect("超时走兜底而不是关闭");
    assert_eq!((startup.columns, startup.lines), (50, 20));
    assert_eq!(startup.cell_size, (0, 0));
    assert!(matches!(startup.deferred.as_slice(), [SessionCommand::Focus(false)]));
  }

  /// 尺寸就绪前被关闭：无可收尾资源，返回 None 让 run 发终态。
  #[test]
  fn close_during_wait_aborts_the_session() {
    let (tx, rx) = bounded(16);
    tx.try_send(SessionCommand::Close).unwrap();
    assert!(
      wait_startup_size(
        &rx,
        StartupSize::AwaitLayout { fallback: (50, 20) },
        Duration::from_secs(1)
      )
      .is_none()
    );
  }

  /// Fixed 是权威尺寸：不经等待，也不吞队列里的命令（留给主循环排空）。
  #[test]
  fn fixed_size_skips_the_wait_and_leaves_the_queue_untouched() {
    let (tx, rx) = bounded(16);
    tx.try_send(resize(10, 5)).unwrap();

    let startup = wait_startup_size(&rx, StartupSize::Fixed(80, 24), Duration::from_secs(1)).expect("Fixed 直接就绪");
    assert_eq!((startup.columns, startup.lines), (80, 24));
    assert!(startup.deferred.is_empty());
    assert!(matches!(
      rx.try_recv().unwrap(),
      SessionCommand::Resize {
        columns: 10,
        lines: 5,
        ..
      }
    ));
  }

  /// 尺寸信任标记（ADR-049）：Resize 到达即可信，超时兜底不可信，Fixed 可信。
  #[test]
  fn size_trust_follows_the_size_source() {
    let (tx, rx) = bounded(16);
    tx.try_send(resize(120, 40)).unwrap();
    let startup = wait_startup_size(
      &rx,
      StartupSize::AwaitLayout { fallback: (96, 30) },
      Duration::from_secs(1),
    )
    .expect("有 Resize 即就绪");
    assert!(startup.size_trusted, "Resize 报的尺寸可信");

    let (_tx, rx) = bounded(16);
    let startup = wait_startup_size(
      &rx,
      StartupSize::AwaitLayout { fallback: (96, 30) },
      Duration::from_millis(5),
    )
    .expect("超时走兜底而不是关闭");
    assert!(!startup.size_trusted, "超时兜底的尺寸不可信");

    let (_tx, rx) = bounded(16);
    let startup = wait_startup_size(&rx, StartupSize::Fixed(80, 24), Duration::from_millis(5)).expect("Fixed 直接就绪");
    assert!(startup.size_trusted, "Fixed 的尺寸权威在调用方");
  }

  fn plain_line(text: &str) -> StoredLine {
    vec![StoredRun {
      text: text.to_owned(),
      style: StoredStyle::default(),
    }]
  }

  fn pending_hold() -> Option<RestoreHold> {
    Some(RestoreHold::Pending {
      lines: vec![plain_line("old output")],
      divider: "-- d --".to_owned(),
    })
  }

  /// 门控灌入（ADR-049）：Pending 遇 Resize 按当前尺寸灌入，ADR-039 的
  /// 契约（内容进历史、视口干净）在灌入那一刻就成立。
  #[test]
  fn restore_hold_pours_on_the_first_resize() {
    let mut hold = pending_hold();
    assert!(!restore_poured(&hold), "未灌入前回滚文件不可写");

    let mut model = TerminalModel::new(96, 30);
    advance_restore_hold(&mut hold, &mut model, true);
    assert!(matches!(hold, Some(RestoreHold::Armed { .. })), "灌入后进入 Armed 窗口");
    assert!(restore_poured(&hold));
    assert!(
      model.snapshot().rendered_text().trim().is_empty(),
      "灌入内容只进历史，视口干净"
    );
    assert!(model.snapshot().history_size > 0);
  }

  /// 门控重灌（ADR-049）：Armed 窗口内行数增长会吸回灌入内容，清掉按新
  /// 尺寸重灌；减行/等行没有吸回，不重灌。
  #[test]
  fn restore_hold_repours_on_growth_only() {
    let mut hold = pending_hold();
    let mut model = TerminalModel::new(96, 30);
    advance_restore_hold(&mut hold, &mut model, true);

    model.resize(120, 40);
    advance_restore_hold(&mut hold, &mut model, true);
    assert!(
      model.snapshot().rendered_text().trim().is_empty(),
      "吸回发生后重灌，视口不再被恢复内容占据"
    );
    assert_eq!(model.snapshot().history_size, 2, "重灌后只有正文 + 分界行，无重复");

    let before = model.snapshot().history_size;
    model.resize(80, 20);
    advance_restore_hold(&mut hold, &mut model, false);
    assert_eq!(model.snapshot().history_size, before, "减行没有吸回，不需要重灌");
    assert!(matches!(hold, Some(RestoreHold::Armed { .. })));
  }

  /// 门控关闭（ADR-049）：首字节后窗口关闭，此后的 resize 不再触碰内容；
  /// 关闭态与 Armed 态的回滚文件都可写，只有 Pending 不可写。
  #[test]
  fn restore_hold_closes_and_gates_persist() {
    let mut hold: Option<RestoreHold> = None;
    let mut model = TerminalModel::new(96, 30);
    let history = model.snapshot().history_size;
    advance_restore_hold(&mut hold, &mut model, true);
    assert_eq!(model.snapshot().history_size, history, "关闭态遇 resize 无操作");
    assert!(restore_poured(&hold), "无可恢复内容时可写");

    let armed = Some(RestoreHold::Armed {
      lines: vec![plain_line("old output")],
      divider: "-- d --".to_owned(),
    });
    assert!(restore_poured(&armed), "已灌入可写");
    assert!(!restore_poured(&pending_hold()), "未灌入不可写");
  }

  /// 运行中开关记录（ADR-039）：关掉即删本格文件并停写，重新打开后随新生
  /// 成输出恢复写盘；关闭态不排写盘定时器（不留 0 延时空转）。
  #[test]
  fn scrollback_switch_stops_and_resumes_writes() {
    let dir = std::env::temp_dir().join(format!("zhimaterm-scrollback-switch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    let path = dir.join("1.log");
    let (control, _events) = bounded(8);
    let mut terminal = TerminalModel::new(40, 8);
    let idle = || {
      Instant::now()
        .checked_sub(SCROLLBACK_IDLE + Duration::from_millis(1))
        .unwrap()
    };

    let mut state = ScrollbackState::new(Some(path.clone()), None, 100);
    terminal.advance(b"recorded\r\n");
    state.note_output();
    state.last_output = idle();
    state.tick(&terminal, &control, true);
    assert!(std::fs::read_to_string(&path).unwrap().contains("recorded"));

    // 关掉：文件立即删除，再有输出也不写
    state.set_path(None);
    assert!(!path.exists(), "关掉记录即删本格文件");
    terminal.advance(b"while off\r\n");
    state.note_output();
    state.last_output = idle();
    state.tick(&terminal, &control, true);
    assert!(!path.exists(), "关闭态不再写盘");
    assert!(state.next_wakeup().is_none(), "关闭态不排写盘定时器");

    // 重新打开：新输出触发写盘，当前回滚整体落一次
    state.set_path(Some(path.clone()));
    terminal.advance(b"re-enabled\r\n");
    state.note_output();
    state.last_output = idle();
    state.tick(&terminal, &control, true);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("re-enabled"));
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 右键回归鼠标上报（ADR-063）后，右键松开不能把进行中的左键拖选提前
  /// 结束：本地选区只认左键的按下/移动/松开。
  #[test]
  fn right_release_does_not_finish_a_left_drag_selection() {
    let mut model = TerminalModel::new(20, 4);
    model.advance(b"hello world");
    let mut state = SessionState::default();
    let gesture = |action| MouseGesture {
      action,
      column: 1,
      row: 0,
      side: CellSide::Left,
      modifiers: GestureModifiers::default(),
    };
    assert!(apply_local_mouse(
      &gesture(MouseAction::Press {
        button: MouseButton::Left,
        click_count: 1,
      }),
      &mut model,
      &mut state
    ));
    assert!(!apply_local_mouse(
      &gesture(MouseAction::Release(MouseButton::Right)),
      &mut model,
      &mut state
    ));
    assert!(state.selecting, "右键松开不该结束左键拖选");
    assert!(apply_local_mouse(
      &gesture(MouseAction::Release(MouseButton::Left)),
      &mut model,
      &mut state
    ));
    assert!(!state.selecting);
  }

  /// OSC 7 上报后 cwd 以它为准并去重；PEB 采样停止，且不再排任何采样定时器
  /// （ADR-070）。回归点：曾经 OSC 7 接管后新输出仍把 pending 打开，而采样
  /// 分支已停用，`next_wakeup` 永久返回 0，worker 空转一整核。
  #[test]
  fn osc7_cwd_is_authoritative_and_stops_peb_wakeups() {
    let dir = std::env::temp_dir();
    let (tx, rx) = bounded(4);
    let mut state = ScrollbackState::new(None, Some(std::process::id()), 100);
    assert!(state.next_wakeup().is_some(), "PEB 来源启动时先安排一次采样");

    state.report_osc7(dir.clone(), &tx);
    assert!(
      matches!(state.cwd.source, CwdSource::Osc7),
      "收到 OSC 7 后停止 PEB 采样"
    );
    assert!(matches!(
      rx.try_recv(),
      Ok(ControlEvent::CwdChanged(path)) if path == dir
    ));

    // 接管后的输出不得重新打开采样定时器（回归：这里曾让 worker 永久 0 延时自旋）
    state.note_output();
    assert!(state.next_wakeup().is_none(), "OSC 7 接管后不再排 PEB 采样定时器");

    state.report_osc7(dir, &tx);
    assert!(rx.try_recv().is_err(), "相同目录不重复上报");
  }

  /// PEB 来源的唤醒契约：启动先采一次；新输出后重排一次且间隔未到不返回
  /// 0 延时；到点采样后清 pending，空闲 shell 不再醒来。
  #[test]
  fn peb_cwd_sampling_has_exactly_one_wakeup_per_output() {
    let (tx, _rx) = bounded(8);
    let mut state = ScrollbackState::new(None, Some(std::process::id()), 100);
    let terminal = TerminalModel::new(20, 4);

    assert!(state.next_wakeup().is_some(), "启动即排第一次采样");
    state.tick(&terminal, &tx, true);
    assert!(state.next_wakeup().is_none(), "采样后没有新输出就不再醒来");

    state.note_output();
    let wait = state.next_wakeup().expect("新输出应重新排采样");
    assert!(wait > Duration::ZERO, "采样间隔未到前不能返回 0");

    // 把上次采样时刻推回一个完整间隔，模拟到期（不 sleep 2 秒）
    if let CwdSource::Peb { last_sample, .. } = &mut state.cwd.source {
      *last_sample = Instant::now()
        .checked_sub(CWD_SAMPLE_INTERVAL + Duration::from_millis(1))
        .unwrap();
    }
    assert_eq!(state.next_wakeup(), Some(Duration::ZERO), "到点后叫醒 tick 采样");
    state.tick(&terminal, &tx, true);
    assert!(state.next_wakeup().is_none(), "采完即停，不排 0 延时唤醒");
  }

  /// 本次测试进程专属的临时目录（已建好），调用方用完自行删除。
  fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("zhimaterm-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir
  }

  /// 签一条 7577 报告的原始序列；`fields` 是 `pid=`/`time=` 之后的正文。
  fn signed_report(token: &str, pid: u32, time: u64, fields: &str) -> String {
    use sha2::{Digest, Sha256};

    let body = format!("pid={pid}:time={time}:{fields}");
    let mac = hex::encode(Sha256::digest(format!("{body}:{token}").as_bytes()));
    format!("\x1b]7577;{body}:mac={mac}\x07")
  }

  /// 一条 `pi --session <id>` 的恢复报告，cwd 指向 `cwd`。
  fn resume_report(token: &str, pid: u32, time: u64, id: &str, cwd: &std::path::Path) -> String {
    use base64::Engine;

    let encode = |text: &str| base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let argv = ["pi", "--session", id].map(encode).join(",");
    signed_report(
      token,
      pid,
      time,
      &format!("argv={argv}:cwd={}", encode(&cwd.to_string_lossy())),
    )
  }

  /// 把目录写成 OSC 7 的 `file://` URI：与集成脚本同一形式（盘符路径是
  /// `file:///C:/...`），保留字符做百分号编码。
  fn file_uri(path: &std::path::Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = if text.starts_with('/') {
      text
    } else {
      format!("/{text}")
    };
    let mut uri = String::from("file://");
    for byte in text.bytes() {
      if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/' | b':') {
        uri.push(byte as char);
      } else {
        uri.push_str(&format!("%{byte:02X}"));
      }
    }
    uri
  }

  /// OSC 7577 从 PTY 字节流到私有记录的完整旁路：验 MAC、按 pid 归属、
  /// 写记录、再按 clear 删除；报告本身不进终端网格。记录的 `captured_at`
  /// 是终端接受报告的时间，不是程序自报的 `time`。
  #[test]
  fn agent_resume_report_is_persisted_and_cleared() {
    use super::AgentResumeState;

    let token = "test-token-0123456789";
    let dir = temp_dir("agent-record");
    let path = dir.join("1.json");
    let pid = std::process::id();
    // 自报时间落在 ±60 秒窗内，但故意偏离本地时钟
    let reported = super::unix_now() - 30;
    let report = resume_report(token, pid, reported, "abc", &dir);

    let (tx, rx) = bounded(4);
    let mut state = AgentResumeState::new(Some(token.to_owned()), Some(path.clone()), Some(pid));
    let before = super::unix_now();
    let visible = state.filter(Cow::Borrowed(report.as_bytes()), &tx);
    let after = super::unix_now();
    assert!(visible.is_empty(), "7577 不能漏进 VT 核心");
    let record = crate::AgentSessionRecord::load_from(&path)
      .expect("记录应可读")
      .expect("记录应存在");
    assert_eq!(record.tool, "pi");
    assert_eq!(record.session_id.as_deref(), Some("abc"));
    assert_eq!(record.pid, pid);
    assert_eq!(record.simple_resume_command(), Some(vec!["pi", "--session", "abc"]));
    assert!(
      (before..=after).contains(&record.captured_at),
      "captured_at 记终端接受报告的时间，实际 {}（自报 {}）",
      record.captured_at,
      reported
    );
    assert!(matches!(rx.try_recv(), Ok(ControlEvent::AgentSession(Some(_)))));

    let clear = signed_report(token, pid, super::unix_now(), "clear=1");
    state.filter(Cow::Borrowed(clear.as_bytes()), &tx);
    assert!(!path.exists(), "clear 应删除本格记录");
    assert!(matches!(rx.try_recv(), Ok(ControlEvent::AgentSession(None))));
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 报告的 pid 必须在本会话 shell 的进程树里（ADR-069）：别处的进程即使
  /// 拿到 token 也建不了记录。同一 pid 的报告时间必须单调，旧报告不能把
  /// 新会话覆盖回去。
  #[test]
  fn agent_resume_rejects_foreign_pids_and_stale_reports() {
    use super::AgentResumeState;

    let token = "test-token-0123456789";
    let dir = temp_dir("agent-ownership");
    let path = dir.join("1.json");
    let pid = std::process::id();
    // 远超各平台的 pid 上限：进程表里必然没有它
    let foreign_pid = 0x7fff_fff0;
    let (tx, rx) = bounded(8);
    let mut state = AgentResumeState::new(Some(token.to_owned()), Some(path.clone()), Some(pid));

    let foreign = resume_report(token, foreign_pid, super::unix_now(), "evil", &dir);
    state.filter(Cow::Borrowed(foreign.as_bytes()), &tx);
    assert!(!path.exists(), "不在本会话进程树里的 pid 不得建立记录");
    assert!(rx.try_recv().is_err(), "被拒绝的报告不发事件");

    let now = super::unix_now();
    let first = resume_report(token, pid, now, "first", &dir);
    state.filter(Cow::Borrowed(first.as_bytes()), &tx);
    // 时间更早的报告仍在时间窗内，但同一 pid 的时间必须单调
    let older = resume_report(token, pid, now - 1, "older", &dir);
    state.filter(Cow::Borrowed(older.as_bytes()), &tx);
    let record = crate::AgentSessionRecord::load_from(&path).unwrap().unwrap();
    assert_eq!(record.session_id.as_deref(), Some("first"), "旧报告不得覆盖更新的会话");

    let newer = resume_report(token, pid, now + 1, "newer", &dir);
    state.filter(Cow::Borrowed(newer.as_bytes()), &tx);
    let record = crate::AgentSessionRecord::load_from(&path).unwrap().unwrap();
    assert_eq!(record.session_id.as_deref(), Some("newer"));
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 运行中开关记录（ADR-069）：关闭即删本格文件并撤下 UI 上的恢复状态；
  /// 重新打开后内存里的旧记录已清掉，等下一条合法报告再落盘；记录还在时
  /// 换路径则立即补写。
  #[test]
  fn agent_record_follows_the_runtime_switch() {
    use super::AgentResumeState;

    let token = "test-token-0123456789";
    let dir = temp_dir("agent-switch");
    let path = dir.join("1.json");
    let other = dir.join("2.json");
    let pid = std::process::id();
    let (tx, rx) = bounded(8);
    let mut state = AgentResumeState::new(Some(token.to_owned()), Some(path.clone()), Some(pid));

    let first = resume_report(token, pid, super::unix_now(), "abc", &dir);
    state.filter(Cow::Borrowed(first.as_bytes()), &tx);
    assert!(path.exists());
    assert!(matches!(rx.try_recv(), Ok(ControlEvent::AgentSession(Some(_)))));

    state.set_path(None, &tx);
    assert!(!path.exists(), "关掉记录即删本格文件");
    assert!(matches!(rx.try_recv(), Ok(ControlEvent::AgentSession(None))));

    // 关闭后仍在运行的 Pi 继续发 7577：不能只把记录留在内存里再弹提示。
    let disabled = resume_report(token, pid, super::unix_now(), "disabled", &dir);
    state.filter(Cow::Borrowed(disabled.as_bytes()), &tx);
    assert!(!path.exists(), "关闭后不得落盘");
    assert!(rx.try_recv().is_err(), "关闭后不得再发恢复事件");

    state.set_path(Some(path.clone()), &tx);
    assert!(!path.exists(), "关闭时清掉的记录不会凭内存补写");
    let again = resume_report(token, pid, super::unix_now(), "abc", &dir);
    state.filter(Cow::Borrowed(again.as_bytes()), &tx);
    assert!(path.exists());
    assert!(rx.try_recv().is_ok());

    state.set_path(Some(other.clone()), &tx);
    assert!(other.exists(), "已有记录应立即补写到新路径");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 用户点「忽略」带的 expected identity 只清匹配记录；迟到的报告已经换成
  /// 新会话时，旧提示不能把新记录删掉。
  #[test]
  fn agent_discard_only_clears_the_matching_identity() {
    use super::AgentResumeState;

    let token = "test-token-0123456789";
    let dir = temp_dir("agent-discard");
    let path = dir.join("1.json");
    let pid = std::process::id();
    let (tx, rx) = bounded(8);
    let mut state = AgentResumeState::new(Some(token.to_owned()), Some(path.clone()), Some(pid));
    let report = resume_report(token, pid, super::unix_now(), "abc", &dir);
    state.filter(Cow::Borrowed(report.as_bytes()), &tx);
    let record = crate::AgentSessionRecord::load_from(&path).unwrap().unwrap();
    assert!(rx.try_recv().is_ok());

    let stale = crate::AgentRecordIdentity {
      captured_at: record.captured_at + 1,
      ..record.identity()
    };
    state.discard(stale, &tx);
    assert!(path.exists(), "不匹配的 ignore 不能删新记录");
    assert!(rx.try_recv().is_err());

    state.discard(record.identity(), &tx);
    assert!(!path.exists());
    assert!(matches!(rx.try_recv(), Ok(ControlEvent::AgentSession(None))));

    // 重启后 worker 内存里没有本轮报告；忽略仍要能删掉盘上的旧记录。
    let restart_path = dir.join("2.json");
    let restart_record = crate::AgentSessionRecord::new("pi", Some("restart".to_owned()), dir.clone(), vec![], 2, pid);
    restart_record.write_to(&restart_path).unwrap();
    let mut restarted = AgentResumeState::new(Some(token.to_owned()), Some(restart_path.clone()), Some(pid));
    restarted.discard(restart_record.identity(), &tx);
    assert!(!restart_path.exists(), "重启后的旧记录也应被忽略删除");
    assert!(matches!(rx.try_recv(), Ok(ControlEvent::AgentSession(None))));
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// OSC 7 接收端（ADR-070）：设置关闭时不扫描、不拷贝，序列原样交给 VT
  /// 核心；开启时剥掉序列，且只保留当前存在的绝对目录。
  #[test]
  fn osc7_receiver_only_reports_existing_directories_when_enabled() {
    use super::CwdIntegrationState;

    let existing = temp_dir("osc7-receiver");
    let stream = format!(
      "before\x1b]7;{}\x07mid\x1b]7;{}\x07after",
      file_uri(&existing),
      file_uri(&existing.join("missing"))
    );
    let bytes = stream.as_bytes();

    let mut disabled = CwdIntegrationState::new(false);
    let (visible, cwds) = disabled.filter(Cow::Borrowed(bytes));
    assert!(matches!(visible, Cow::Borrowed(_)), "关闭时原样借出，不拷贝");
    assert_eq!(visible.as_ref(), bytes);
    assert!(cwds.is_empty());

    let mut enabled = CwdIntegrationState::new(true);
    let (visible, cwds) = enabled.filter(Cow::Borrowed(bytes));
    assert_eq!(visible.as_ref(), b"beforemidafter");
    assert_eq!(cwds.as_slice(), std::slice::from_ref(&existing));
    let _ = std::fs::remove_dir_all(&existing);
  }

  /// 恢复命令只写白名单模板（ADR-069）：Enter 用 CR。带自定义参数或可疑 id
  /// 的记录折算不出模板，不写任何字节。
  #[test]
  fn resume_input_only_carries_the_whitelisted_template() {
    let record = |id: &str, argv: &[&str]| {
      crate::AgentSessionRecord::new(
        "pi",
        Some(id.to_owned()),
        std::path::PathBuf::from("/tmp/project"),
        argv.iter().map(|arg| arg.to_string()).collect(),
        1,
        7,
      )
    };

    assert_eq!(
      super::resume_input(&record("abc", &["pi", "--session", "abc"])).as_deref(),
      Some(&b"pi --session abc\r"[..])
    );
    assert_eq!(
      super::resume_input(&record("s1", &["pi", "--session", "s1", "-t", "read"])),
      None
    );
    assert_eq!(
      super::resume_input(&record("a;rm -rf /", &["pi", "--session", "a;rm -rf /"])),
      None
    );
  }
}
