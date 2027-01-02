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
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::agent::{self, AgentRecordIdentity, AgentSessionRecord};
use super::osc::OscScanner;
use super::program_resume::{self, ReportAction};
use super::scrollback;
use super::transport::{self, Transport};
use anyhow::{Context, Result};
use smol::channel::{Receiver, Sender, TryRecvError, TrySendError};

use super::{
  CommandMark, CommandMarkKind, ControlEvent, ExitReason, HoveredLink, PointerShape, ProgressState,
  SHUTDOWN_STEP_TIMEOUT, SessionCommand, SessionConfig, SessionExit, SessionTarget, StartupSize,
};
use zhimaterm_base::input::{GestureModifiers, MouseAction, MouseButton, MouseGesture, WheelDirection};
use zhimaterm_terminal::WindowSize;
use zhimaterm_terminal::backend::BackendKind;
use zhimaterm_terminal::{
  CompressionStep, MouseDispatch, SelectionKind, StoredLine, TermRequest, TerminalModel, TerminalSnapshot,
};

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
/// 空闲压缩的触发空闲期（RS-19，BDD 未给数字）：输出停止这么久才跑第一批。
/// 取 5 秒——与空闲写盘（2 秒）错开，落盘先行、压缩不与它挤同一窗口；
/// 一批 step 本身有工作量上限，触发晚一点不损压缩吞吐。
const COMPRESS_IDLE_TRIGGER: Duration = Duration::from_secs(5);
/// 压缩批间隔：一次 step 是一批，批间留一点给命令与输出；按键回显路径
/// 每轮都先排空命令队列，这个间隔就是压缩期间回显延迟的上界（远小于
/// 一个帧间隔，RS-19）。
const COMPRESS_BATCH_INTERVAL: Duration = Duration::from_millis(2);

/// 空闲压缩的调度状态机（RS-19）：不持真实时钟，输入 now、输出下一唤醒。
/// 生命周期：新输出武装触发 → 空闲满触发期跑第一批 → 逐批排程直到 step
/// 报完 → 回到未武装；期间新输出让位（武装重置，进行中的批次停下）。
/// 核心不支持压缩时（alacritty，或 ghostty 在首次触发时报 Unsupported）
/// 整个沉默：不武装、不排任何唤醒。
struct CompressionScheduler {
  /// 核心是否提供压缩步进：后端决定初值，核心报 Unsupported 后转假
  /// （会话存活期内不再变回真）
  enabled: bool,
  /// 最近一次输出的时刻：Some = 等空闲触发；None = 无待压账（触发过或
  /// 还没有输出）。开工即武装：恢复出的历史可能本就有可压缩的页
  armed_since: Option<Instant>,
  /// 分批进行中：批间按 `COMPRESS_BATCH_INTERVAL` 排程
  running: bool,
  /// 上次看到的压缩活动代数：一批做完后核心又有新进展（代数变化）
  /// 时重新武装——核心契约：COMPLETE 后直到 activity 变化才需要续做
  activity: u64,
}

impl CompressionScheduler {
  fn new(enabled: bool) -> Self {
    Self {
      enabled,
      // enabled = false（alacritty）恒 None：不排任何压缩唤醒
      armed_since: enabled.then(Instant::now),
      running: false,
      activity: 0,
    }
  }

  /// 新输出到达：压缩让路（RS-19）——进行中的批次停下，触发基准重置
  fn note_output(&mut self, now: Instant) {
    self.running = false;
    if self.enabled {
      self.armed_since = Some(now);
    }
  }

  /// 是否该跑一批（到点判定）：分批进行中恒真；否则等空闲满触发期
  fn due(&mut self, now: Instant, activity: u64) -> bool {
    if !self.enabled {
      return false;
    }
    if self.running {
      return true;
    }
    // 活动代数在一批做完之后变了 = 核心又有可压缩的内容：重新武装
    if activity != self.activity {
      self.activity = activity;
      self.armed_since = Some(now);
    }
    let Some(armed) = self.armed_since else {
      return false;
    };
    now.duration_since(armed) >= COMPRESS_IDLE_TRIGGER
  }

  /// 下一次需要醒来的等待：进行中 → 批间隔；待触发 → 距触发期剩余
  fn next_wakeup(&self, now: Instant) -> Option<Duration> {
    if !self.enabled {
      return None;
    }
    if self.running {
      return Some(COMPRESS_BATCH_INTERVAL);
    }
    let armed = self.armed_since?;
    Some(COMPRESS_IDLE_TRIGGER.saturating_sub(now.duration_since(armed)))
  }

  /// 调用方跑完一批 `compress_step()` 后报账：还有后续批 → 进入分批态；
  /// 报完 → 回到未武装（空闲且无新输出时不再醒来）；核心不支持 →
  /// 永久停排
  fn step_done(&mut self, step: CompressionStep, activity: u64) {
    self.activity = activity;
    match step {
      CompressionStep::Unsupported => {
        self.enabled = false;
        self.running = false;
        self.armed_since = None;
      }
      CompressionStep::Pending => self.running = true,
      CompressionStep::Complete => {
        self.running = false;
        self.armed_since = None;
      }
    }
  }
}

/// kitty 动画的调度状态机（GX-04/05）：不持真实时钟，毫秒值来自 worker
/// 的单调时钟。`next_frame_ms` 是核心报的下一帧时刻；到点的那次 tick 就
/// 是帧边界（调用方置脏出新帧），核心报 None 即停止排程（图像删除、
/// 程序停止动画），备用屏期间不排任何动画唤醒。
#[derive(Default)]
struct AnimationScheduler {
  next_frame_ms: Option<u64>,
}

impl AnimationScheduler {
  /// 每轮推进一步：`tick` 是核心的 `animation_tick`（注入便于测试）。
  /// 返回（本步是否推进了帧, 距下一帧的等待）。
  fn tick(
    &mut self,
    now_ms: u64,
    alt_screen: bool,
    mut tick: impl FnMut(u64) -> Option<u64>,
  ) -> (bool, Option<Duration>) {
    // GX-05：备用屏期间动画不可见，不排唤醒；出备用屏后由下一轮重新排
    if alt_screen {
      self.next_frame_ms = None;
      return (false, None);
    }
    let due = self.next_frame_ms.is_some_and(|deadline| now_ms >= deadline);
    let next = tick(now_ms);
    self.next_frame_ms = next;
    let wait = next.map(|deadline| Duration::from_millis(deadline.saturating_sub(now_ms)));
    (due, wait)
  }
}

/// 会话级选项：装到终端模型上的宿主设置（明暗、⌥ 语义、相对路径的
/// 识别目录）。worker 是唯一所有者——设置命令与启动路径先写
/// 进这里，再应用到模型；快照门换入重建模型后从这里一次性重装，换入
/// 不会丢掉此前已生效的选项。
#[derive(Default)]
struct SessionOptions {
  /// 当前主题（快照恢复与 CSI 11 应答都要它）
  scheme: Option<Arc<zhimaterm_base::theme::ColorScheme>>,
  option_as_alt: bool,
  /// 相对路径识别目录：`(是否允许, 当前目录)`
  link_directory: (bool, Option<std::path::PathBuf>),
}

impl SessionOptions {
  /// 把全部选项装到一个模型上。新模型与快照换入的模型都走这一处。
  fn install(&self, terminal: &mut TerminalModel) {
    if let Some(scheme) = &self.scheme {
      terminal.set_scheme(Arc::clone(scheme));
      terminal.set_color_scheme_dark(is_dark_scheme(scheme));
    }
    terminal.set_option_as_alt(self.option_as_alt);
    // kitty 图像介质（GX-06）恒全开（ADR-079）
    terminal.set_kitty_image_media(true, true, true);
    let (allowed, directory) = &self.link_directory;
    apply_link_directory(terminal, *allowed, directory.as_deref());
  }
}

/// worker 的会话级可变状态：本地拖选与 UI 上报的度量。
#[derive(Default)]
struct SessionState {
  /// 本地拖选是否进行中
  selecting: bool,
  /// 单元格像素尺寸，由 UI 上报；CSI 14t 应答与 PTY 像素尺寸都要用
  cell_size: (u16, u16),
  /// 上一次悬停查询的格与结果（HoveredLink 去重的基准）：None = 还没查
  /// 过，首次悬停必发；Some 时按（格, 结果）比较——视图侧换格即清空等
  /// 新回报，同一 token 内换格结果不变，若只按结果去重，新格永远等不到
  /// 回报，下划线与手型消失（UX-10–17）。空白区移动不发回报，但格仍要
  /// 记下来：帧前重校验要用最后查询格。
  hovered_link: Option<HoveredLink>,
  /// 会话选项的唯一所有者（见 [`SessionOptions`]）
  options: SessionOptions,
}

/// 等待结果：任一来源就绪即回到主循环；返回 None 表示来源已关闭。
enum Wakeup {
  Command(SessionCommand),
  Output(ReaderEvent),
  /// 补帧到点：还有内容没发出去，但还没到上一帧间隔。
  Tick,
  /// 子进程退出信号（Windows 本地会话；EOF 不可靠时的唤醒源）
  ChildExit,
  /// UI 关闭：独立于命令队列，队列积压时也必须能唤醒收尾。
  Shutdown,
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
/// `history` 供快照门换入重建的模型（RS-14）；主题与其它会话选项从
/// `state.options` 取（换入后由它一次性重装）。
fn apply_resize(
  (columns, lines, cell_size): ResizeGeometry,
  transport: &mut Transport,
  terminal: &mut TerminalModel,
  state: &mut SessionState,
  restore_hold: &mut Option<RestoreHold>,
  history: usize,
) -> Result<()> {
  let columns = columns.max(2);
  let lines = lines.max(1);
  state.cell_size = cell_size;
  let lines_grew = lines > terminal.size().1;
  // 快照换入先于几何应用：换入的模型已按可信几何出生，随后的
  // apply_geometry 对它只是幂等确认；灌入先于 SIGWINCH 发出（同下）
  pour_snapshot_hold(
    restore_hold,
    terminal,
    zhimaterm_terminal::RestoreGeometry {
      columns,
      lines,
      cell_width: cell_size.0,
      cell_height: cell_size.1,
      history,
    },
    &state.options,
  );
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
  /// ghostty 快照在手、尺寸不可信（RS-14）：快照解码出的终端不能灌进
  /// 已有模型（解码器产出新终端），等首个 Resize 按可信几何重建模型
  /// 整体换入；等待期间不写盘（restore_poured 为假）。
  SnapshotPending { bytes: Vec<u8>, divider: String },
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

/// 快照门的灌入（RS-14）：首个 Resize（可信尺寸）到达时按当前几何重建
/// ghostty 模型整体换入。失败按「没有可恢复内容」处理（RS-15）：保留
/// 现有模型，门就地关闭（此后允许写盘，文件由下一次落盘覆盖）。
/// 其他种类的门原样保留（JSONL 的灌入归 advance_restore_hold）。
/// 换入的模型是全新的核心：此前经延迟命令生效的会话选项（⌥ 语义、
/// 明暗、图像介质、链接目录）都留在被换掉的旧模型里，必须在这里重装。
fn pour_snapshot_hold(
  hold: &mut Option<RestoreHold>,
  terminal: &mut TerminalModel,
  geometry: zhimaterm_terminal::RestoreGeometry,
  options: &SessionOptions,
) {
  if !matches!(hold, Some(RestoreHold::SnapshotPending { .. })) {
    return;
  }
  let Some(RestoreHold::SnapshotPending { bytes, divider }) = hold.take() else {
    return;
  };
  let Some(scheme) = options.scheme.clone() else {
    return;
  };
  if let Ok(mut restored) = TerminalModel::restore_ghostty_from_snapshot(&bytes, geometry, &divider, scheme) {
    options.install(&mut restored);
    *terminal = restored;
  }
}

/// 回滚文件只能被已含恢复内容的模型覆盖（ADR-049）：Pending /
/// SnapshotPending 意味着开工尺寸不可信、恢复从未发生，此时写盘会把
/// 上一份历史抹成空屏（RS-14 的等待期间不写盘）。
fn restore_poured(hold: &Option<RestoreHold>) -> bool {
  !matches!(
    hold,
    Some(RestoreHold::Pending { .. } | RestoreHold::SnapshotPending { .. })
  )
}

/// 尺寸等待的唤醒源：命令、关闭、定时器各自有形，不能把定时器与通道断开混为一谈。
enum StartupWakeup {
  Command(SessionCommand),
  Shutdown,
  Timer,
  Closed,
}

/// 关闭信号只排一个就够：重复关闭共享同一次唤醒，队列满不代表关闭丢失。
fn shutdown_pending(shutdown: &Receiver<()>) -> bool {
  match shutdown.try_recv() {
    Ok(()) | Err(TryRecvError::Closed) => true,
    Err(TryRecvError::Empty) => false,
  }
}

/// 等待 UI 上报真实行列。`Resize` 是尺寸的权威信号；期间积压的其他命令不能
/// 丢——主题等设置在 spawn 后立刻发出，早于首帧 Resize。连续多条 Resize 取
/// 最后一条：首帧 layout 可能连报两帧尺寸，恢复要按最终那条折行。返回 None
/// 表示等待期间会话被关闭（或命令/关闭通道断开）。
fn wait_startup_size(
  commands: &Receiver<SessionCommand>,
  shutdown: &Receiver<()>,
  requested: StartupSize,
  wait: Duration,
) -> Option<Startup> {
  if shutdown_pending(shutdown) {
    return None;
  }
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
    if shutdown_pending(shutdown) {
      return None;
    }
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
    let wakeup = smol::block_on(smol::future::or(
      async {
        match commands.recv().await {
          Ok(command) => StartupWakeup::Command(command),
          Err(_) => StartupWakeup::Closed,
        }
      },
      smol::future::or(
        async {
          let _ = shutdown.recv().await;
          StartupWakeup::Shutdown
        },
        async {
          smol::Timer::after(remaining).await;
          StartupWakeup::Timer
        },
      ),
    ));
    match wakeup {
      // 回到循环顶再排空：同帧连发的多条 Resize 取最后一条，排到的
      // Close 仍然生效
      StartupWakeup::Command(SessionCommand::Resize {
        columns: reported,
        lines: reported_lines,
        cell_width,
        cell_height,
      }) => {
        columns = reported;
        lines = reported_lines;
        cell_size = (cell_width, cell_height);
        size_ready = true;
      }
      StartupWakeup::Command(SessionCommand::Close) => return None,
      StartupWakeup::Command(other) => deferred.push(other),
      // 定时器到点回循环顶，由 deadline 检查兜底返回；关闭或通道断开
      // 都等价会话被丢弃。
      StartupWakeup::Timer => {}
      StartupWakeup::Shutdown | StartupWakeup::Closed => return None,
    }
  }
}

pub(super) fn run(
  config: SessionConfig,
  commands: Receiver<SessionCommand>,
  shutdown: Receiver<()>,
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
  // 本地格才采工作目录、才有回滚文件（ADR-039）
  // 相对路径识别目录的开放范围（UX-14）：本地非 WSL 会话跟随会话当前
  // 目录；WSL 恒不识别（子系统路径不是本地文件）。启动目录
  // 在第一次 cwd 上报前兜底（UX 契约）。
  let SessionTarget::Local { shell } = &target;
  let link_dir_allowed = !shell.is_wsl();
  let startup_cwd = shell.cwd().map(|path| path.to_path_buf());

  if shutdown_pending(&shutdown) {
    emit_control(
      &control,
      ControlEvent::Exited(SessionExit {
        description: "会话已关闭".into(),
        reason: ExitReason::Closed,
      }),
    );
    return Ok(());
  }

  // 尺寸就绪再开工（ADR-046）：PTY 的行列是子进程的出生属性，回滚恢复也
  // 要在最终宽度上折行。等待期间被关闭则无可收尾的资源，回滚文件也不能
  // 拿空模型覆盖上一份。
  let Some(startup) = wait_startup_size(&commands, &shutdown, size, STARTUP_SIZE_WAIT) else {
    emit_control(
      &control,
      ControlEvent::Exited(SessionExit {
        description: "会话已关闭".into(),
        reason: ExitReason::Closed,
      }),
    );
    return Ok(());
  };
  if shutdown_pending(&shutdown) {
    emit_control(
      &control,
      ControlEvent::Exited(SessionExit {
        description: "会话已关闭".into(),
        reason: ExitReason::Closed,
      }),
    );
    return Ok(());
  }

  let mut transport = transport::open(&target, startup.columns, startup.lines, number, cwd_integration)?;
  drop(target);

  let size_trusted = startup.size_trusted;
  let (columns, lines, cell_size) = (startup.columns, startup.lines, startup.cell_size);

  // 连接期附带产物一条路径取出，经控制事件交给 UI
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
  // 回滚文件的落点（RS-17）：ghostty 写/读 `<编号>.snapshot`，同编号的
  // `.log` 是待清理的旧文件；alacritty 维持 `<编号>.log` JSONL 不变
  // （RS-18），`.snapshot` 是旧文件。
  let scrollback_paths = scrollback.map(|configured| scrollback_paths_for(configured, backend));
  // 回滚恢复按后端分派（RS-17：后端换了不恢复对方的文件）：ghostty 走
  // 核心快照（RS-06–15），alacritty 走 JSONL 灌入且行为不变（RS-18）。
  // 门控沿用 ADR-049：可信尺寸开工即恢复；超时兜底的尺寸只够 PTY 开工，
  // 内容留在手里等首个 Resize——否则列数不对（满宽背景行被折行撕裂），
  // 行数随后的修正还会把内容吸回视口。失败一律按「没有可恢复内容」
  // 正常启动（RS-15），文件保留到下一次落盘覆盖。
  let mut restore_hold: Option<RestoreHold> = None;
  if let Some(paths) = &scrollback_paths {
    match backend {
      BackendKind::Ghostty => {
        let geometry = zhimaterm_terminal::RestoreGeometry {
          columns,
          lines,
          cell_width: cell_size.0,
          cell_height: cell_size.1,
          history,
        };
        if size_trusted {
          if let Some(restored) = scrollback::restore_snapshot(
            &paths.write,
            geometry,
            Arc::new(zhimaterm_base::theme::default_theme().scheme),
          ) {
            terminal = restored;
          }
        } else if let Some((bytes, divider)) = scrollback::read_snapshot(&paths.write) {
          restore_hold = Some(RestoreHold::SnapshotPending { bytes, divider });
        }
      }
      BackendKind::Alacritty => {
        if size_trusted {
          scrollback::restore(&paths.write, &mut terminal, history);
        } else if let Some((lines, divider)) = scrollback::read(&paths.write, history) {
          restore_hold = Some(RestoreHold::Pending { lines, divider });
        }
      }
    }
  }
  // kitty 图像介质（GX-06）：file/temp/shared 全开（库在 Windows 不支持
  // shared memory，选项照设由核心如实应答）。放在恢复之后：快照成功时
  // 模型被整体换入，选项要对换入后的模型生效。
  terminal.set_kitty_image_media(true, true, true);
  // 还没有 cwd 上报时用会话的启动目录兜底（UX-10 的目录来源契约）
  if let Some(cwd) = &startup_cwd {
    apply_link_directory(&mut terminal, link_dir_allowed, Some(cwd));
  }
  let shell_pid = extras.shell_pid;
  let mut agent_resume = AgentResumeState::new(extras.osc7577_token, agent_record, shell_pid);
  // OSC 7 扫描器只对 alacritty 会话装（CORE-21 / ADR-078 移除清单 11）：
  // ghostty 核心原生解析 OSC 7，序列进核心不再前置剥离，cwd 经 PWD 回调
  // 出 `Cwd` 请求；alacritty 核心不解析，应用层扫描器继续承担（D2）。
  let mut cwd_reports = CwdIntegrationState::new(osc7_scanner_enabled(cwd_integration, backend));
  // 回滚状态按「本地格」建，不按「有回滚文件」建：工作目录采样挂在这里，
  // 关掉回滚（path 为 None）只停写盘，不能连带停掉 cwd 上报（ADR-039）。
  // 保留窗口取滚动历史设置：与终端内存里的历史同量级。
  let mut scrollback_state = {
    let (path, stale) = match &scrollback_paths {
      Some(paths) => (Some(paths.write.clone()), paths.stale.clone()),
      None => (None, None),
    };
    Some(ScrollbackState::new(
      path,
      stale,
      ScrollbackKind::of(backend),
      shell_pid,
      history,
    ))
  };
  let mut resize_gate = ResizeGate::new();
  // 空闲压缩（RS-19）：只对提供压缩步进的核心装调度器；alacritty 恒不排
  // 压缩唤醒，ghostty 若平台不支持则在第一次触发时探明并停止
  let mut compression = CompressionScheduler::new(backend == BackendKind::Ghostty);
  // kitty 动画（GX-04/05）：worker 自己的单调毫秒时钟，跨 tick 调用同源
  let clock_base = Instant::now();
  let mut animation = AnimationScheduler::default();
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
    options: SessionOptions {
      link_directory: (link_dir_allowed, startup_cwd.clone()),
      ..SessionOptions::default()
    },
    ..SessionState::default()
  };

  emit_control(&control, ControlEvent::Started);
  if let Some(handle) = extras.probe {
    emit_control(&control, ControlEvent::ProbeReady(handle));
  }
  if let Some(probe) = extras.foreground_probe {
    emit_control(&control, ControlEvent::ForegroundProbeReady(probe));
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
      history,
      &control,
    )?;
    closing |= outcome.closing;
    dirty |= outcome.dirty;
  }

  loop {
    if shutdown_pending(&shutdown) {
      closing = true;
    }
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
        history,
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
        history,
        &control,
      )?;
      closing |= outcome.closing;
      dirty |= outcome.dirty;
    }
    // 1.5) 节流暂存的 resize 到点应用（Tick 唤醒回来或排空后的顺路检查）
    if let Some(geometry) = resize_gate.due(Instant::now()) {
      apply_resize(
        geometry,
        &mut transport,
        &mut terminal,
        &mut state,
        &mut restore_hold,
        history,
      )?;
      dirty = true;
    }

    // 2) 输出合并：一轮内把待处理输出解析完，只发一帧。
    //    必须限时：持续刷屏时队列几乎不会空，无限排空会让帧节流检查永远轮不到。
    let drain_deadline = Instant::now() + DRAIN_BUDGET;
    let mut new_output = false;
    if let Some(event) = first_output.take() {
      let (closed, has_data, link_directory_changed) = absorb(
        event,
        &mut terminal,
        &mut agent_resume,
        &mut cwd_reports,
        &mut scrollback_state,
        &control,
        link_dir_allowed,
      )?;
      output_closed |= closed;
      dirty |= has_data || link_directory_changed;
      new_output |= has_data;
    }
    loop {
      if Instant::now() >= drain_deadline {
        break;
      }
      let Ok(event) = output_rx.try_recv() else {
        break;
      };
      let (closed, has_data, link_directory_changed) = absorb(
        event,
        &mut terminal,
        &mut agent_resume,
        &mut cwd_reports,
        &mut scrollback_state,
        &control,
        link_dir_allowed,
      )?;
      output_closed |= closed;
      dirty |= has_data || link_directory_changed;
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
      if let Some(published) = state.tick(&mut terminal, &control, restore_poured(&restore_hold)) {
        apply_link_directory(&mut terminal, link_dir_allowed, Some(&published));
        // PEB 采样也会发布新目录：没有网格输出时同样要让帧前重校验跑一次
        dirty = true;
      }
    }

    // 空闲压缩（RS-19）：输出让路——新输出先重置触发，到点才做一批
    // 有上限的工作。核心不支持（alacritty，或 ghostty 报 Unsupported）
    // 时调度器整个沉默，恒不排唤醒。
    if new_output {
      compression.note_output(Instant::now());
    }
    if compression.due(Instant::now(), terminal.compression_activity()) {
      let step = terminal.compress_step();
      compression.step_done(step, terminal.compression_activity());
    }
    // kitty 动画（GX-04/05）：推进到当前单调毫秒并取下一帧时刻；到点的
    // 那次 tick 就是帧边界，出新帧置脏。备用屏期间不排唤醒。
    let now_ms = clock_base.elapsed().as_millis() as u64;
    let (frame_advanced, animation_wait) =
      animation.tick(now_ms, terminal.is_alt_screen(), |ms| terminal.animation_tick(ms));
    dirty |= frame_advanced;

    // 3) 核心请求：应答策略出动作（GLOSSARY「查询应答」），写入与上报在
    //    这里执行。应答必须按前台程序的输出顺序写回 PTY，否则 DA1/DSR
    //    之类查询会让程序等在超时上。
    let requests = terminal.take_requests();
    for action in plan_requests(requests, &terminal, state.cell_size, boot_title.as_deref()) {
      match action {
        RequestAction::Pty(bytes) => write_bytes(&mut writer, bytes.as_bytes())?,
        RequestAction::Control(event) => emit_control(&control, event),
        // 工作目录（CORE-21/21b）：交 cwd 状态机（去重 + 停 PEB 采样）
        RequestAction::Cwd(path) => {
          dirty |= handle_cwd_request(path, link_dir_allowed, &mut scrollback_state, &mut terminal, &control);
        }
      }
    }

    // 4) 悬停链接按当前画面重校验：同一格的内容会被输出、resize、滚动或
    //    cwd 变化改写，而视图只在格变化时重问；只在有变化的帧前做一次，
    //    空闲 tick 不重复解析。
    if dirty {
      dirty |= revalidate_hovered_link(&mut terminal, &mut state, &control);
    }

    // 5) 到点发帧。通道满时保留这一帧，下个 tick 重试：既不重算，也不丢最后一帧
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
            &mut terminal,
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

    // 6) 终态：poll_exit 是唯一提问点（shell 终态与连接终态合一，ADR-005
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
    // 子进程终态优先报：退出原因比「输出流关闭」具体。
    // 报完立刻回收——句柄失效后 PTY 端口不该再被引用。
    if let Some(exit) = transport.poll_exit()? {
      emit_control(&control, ControlEvent::Exited(exit));
      return finish(
        &mut terminal,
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
      // 输出流 EOF 是 shell 退出后收尾的伴随现象：不能当断线
      // （终态文案与退出归类按 ShellExit，ADR-005/076）
      emit_control(
        &control,
        ControlEvent::Exited(SessionExit {
          description: "Shell 输出流已关闭".into(),
          reason: ExitReason::ShellExit,
        }),
      );
      break;
    }

    // 7) 等待任一来源；有待发内容时启用补帧定时器，同步输出进行中还要按它的
    //    超时时刻醒来——否则空闲期没有任何定时器，超时检查永远轮不到
    let needs_tick = dirty || pending_frame.is_some();
    let sync_wait = terminal
      .sync_deadline()
      .map(|deadline| deadline.saturating_duration_since(Instant::now()));
    // 空闲写回/目录采样也要一个定时器：否则最后一段输出之后再无唤醒
    let scrollback_wait = scrollback_state
      .as_ref()
      .and_then(|state| state.next_wakeup(restore_poured(&restore_hold)));
    // 节流暂存的 resize 到点即醒（ADR-052）：否则静默期满后没有任何唤醒源
    let resize_wait = resize_gate.next_wakeup(Instant::now());
    // 压缩批与动画帧也要唤醒源：否则空闲期排程永远轮不到（RS-19/GX-04）
    let compression_wait = compression.next_wakeup(Instant::now());
    let tick_after = [
      needs_tick.then_some(FRAME_INTERVAL),
      sync_wait,
      scrollback_wait,
      resize_wait,
      compression_wait,
      animation_wait,
    ]
    .into_iter()
    .flatten()
    .min();
    let exit_signal = child_exit.as_ref();
    let wakeup = smol::block_on(smol::future::or(
      async { commands.recv().await.ok().map(Wakeup::Command) },
      smol::future::or(
        async {
          let _ = shutdown.recv().await;
          Some(Wakeup::Shutdown)
        },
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
      ),
    ));

    match wakeup {
      Some(Wakeup::Command(command)) => first_command = Some(command),
      Some(Wakeup::Output(event)) => first_output = Some(event),
      Some(Wakeup::Tick) => {}
      // 单发信号只在子进程退出那刻到一次；醒来后主循环的终态轮询会接手
      Some(Wakeup::ChildExit) => child_exit = None,
      Some(Wakeup::Shutdown) => closing = true,
      None => {
        closing = true;
        output_closed = true;
      }
    }
  }

  // Exited 已在 break 前发出（closing 与 output_closed 两条路径）
  finish(
    &mut terminal,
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
  /// token 的会话（WSL）原样借出，不扫描也不拷贝。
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
  /// 返回本次新发布的目录（未变化为 None），供链接目录跟随（UX-15）。
  fn report_osc7(&mut self, cwd: PathBuf, control: &Sender<ControlEvent>) -> Option<PathBuf> {
    self.source = CwdSource::Osc7;
    self.publish(cwd, control)
  }

  /// 每轮调用：到点且有新输出时读一次 PEB；OSC 7 接管后是空操作。
  /// 返回值同 [`Self::report_osc7`]。
  fn tick(&mut self, now: Instant, control: &Sender<ControlEvent>) -> Option<PathBuf> {
    let CwdSource::Peb {
      pid,
      last_sample,
      pending,
    } = &mut self.source
    else {
      return None;
    };
    if !*pending || now.duration_since(*last_sample) < CWD_SAMPLE_INTERVAL {
      return None;
    }
    *last_sample = now;
    *pending = false;
    zhimaterm_local::cwd::of_process(*pid).and_then(|cwd| self.publish(cwd, control))
  }

  /// 目录变化才上报：相同目录不重复（工作区落盘跟随这次事件）。
  /// 返回本次新发布的目录（未变化为 None）。
  fn publish(&mut self, cwd: PathBuf, control: &Sender<ControlEvent>) -> Option<PathBuf> {
    if self.current.as_deref() == Some(cwd.as_path()) {
      return None;
    }
    self.current = Some(cwd.clone());
    emit_control(control, ControlEvent::CwdChanged(cwd.clone()));
    Some(cwd)
  }
}

/// 本格回滚文件的落点（RS-17）：`write` 是本后端的落盘/恢复文件，
/// `stale` 是后端切换前留下的旧格式文件——落盘成功或关闭记录时清掉。
struct ScrollbackPaths {
  write: PathBuf,
  stale: Option<PathBuf>,
}

/// 配置路径（命名契约的 `<编号>.log`）按后端折算成实际落点。恢复只认
/// `write`：另一后端的文件（`stale`）永不恢复（RS-17），只在清理时触达。
fn scrollback_paths_for(configured: PathBuf, backend: BackendKind) -> ScrollbackPaths {
  let snapshot = scrollback::snapshot_file_of(&configured);
  match backend {
    BackendKind::Ghostty => ScrollbackPaths {
      write: snapshot,
      stale: Some(configured),
    },
    BackendKind::Alacritty => ScrollbackPaths {
      write: configured,
      stale: Some(snapshot),
    },
  }
}

/// 回滚文件的种类（RS-01/RS-17）：后端决定，会话存活期内不变。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScrollbackKind {
  /// alacritty：JSONL 转录（ADR-040），行为不变（RS-18）
  Transcript,
  /// ghostty：核心二进制快照
  Snapshot,
}

impl ScrollbackKind {
  fn of(backend: BackendKind) -> Self {
    match backend {
      BackendKind::Ghostty => Self::Snapshot,
      BackendKind::Alacritty => Self::Transcript,
    }
  }
}

/// 本地格的持久化状态（ADR-039）：空闲时把回滚写回文件，下次启动由新会话
/// 读回；工作目录顺带采样上报给 UI，随工作区落盘。两者共用一个状态但彼此
/// 独立——`path` 为 None 只停写盘，cwd 采样照常。
struct ScrollbackState {
  /// 回滚文件（本后端落点）；None = 记录关闭（设置「关闭后恢复会话内容」
  /// 关掉时）
  path: Option<std::path::PathBuf>,
  /// 另一后端留下的旧格式文件（RS-17 互斥）：本格新文件落定或关闭记录时
  /// 清掉
  stale: Option<std::path::PathBuf>,
  /// 文件种类（后端决定）：写盘分派由此走 JSONL 或快照
  kind: ScrollbackKind,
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
  fn new(
    path: Option<std::path::PathBuf>,
    stale: Option<std::path::PathBuf>,
    kind: ScrollbackKind,
    shell_pid: Option<u32>,
    max_lines: usize,
  ) -> Self {
    Self {
      path,
      stale,
      kind,
      max_lines,
      generation: 0,
      saved_generation: 0,
      last_output: Instant::now(),
      cwd: CwdTracking::new(shell_pid),
      persist_warned: false,
    }
  }

  /// shell integration 上报的真实目录（ADR-070）：转交 cwd 状态机。
  /// 返回本次新发布的目录，供链接目录跟随（UX-14/15）。
  fn report_osc7(&mut self, cwd: PathBuf, control: &Sender<ControlEvent>) -> Option<PathBuf> {
    self.cwd.report_osc7(cwd, control)
  }

  /// 运行中开关记录（设置「关闭后恢复会话内容」）：关掉时停写并删掉本格
  /// 文件连同另一后端的旧格式文件（RS-16/17）——关闭态下这些内容不再有
  /// 落点，留着会在重新打开后把旧内容复活。打开时从下一次空闲写回起按
  /// 新路径写当前回滚。
  fn set_path(&mut self, path: Option<std::path::PathBuf>) {
    if path.is_none() {
      if let Some(old) = self.path.take() {
        scrollback::remove(&old);
      }
      if let Some(stale) = self.stale.take() {
        scrollback::remove(&stale);
      }
    }
    self.path = path;
  }

  /// 回滚写盘的等待时长：门控关闭（恢复内容未灌入，ADR-049）时不参与
  /// 等待。门控只由 Resize 命令打开，若在这里排定时器，到点后 tick 被
  /// 门控跳过且不推进 last_output，next_wakeup 会永远返回 0 延时，worker
  /// 满核空转——非活跃 tab 拿不到首帧 Resize 时必然触发。
  fn persist_wait(&self, persist_allowed: bool) -> Option<std::time::Duration> {
    (persist_allowed && self.path.is_some() && self.generation != self.saved_generation)
      .then(|| SCROLLBACK_IDLE.saturating_sub(self.last_output.elapsed()))
  }

  /// 下一次需要醒来的等待：回滚待写或工作目录待采样。空闲期没有别的
  /// 定时器，不把它并进等待集合，2 秒空闲写回与目录采样永远不会发生。
  /// `persist_allowed` 与 [`ScrollbackState::persist_wait`] 同源，门控关闭时
  /// 写盘不参与等待（避免到期后 tick 被跳过、返回 0 延时自旋）。
  fn next_wakeup(&self, persist_allowed: bool) -> Option<std::time::Duration> {
    [self.persist_wait(persist_allowed), self.cwd.next_wakeup()]
      .into_iter()
      .flatten()
      .min()
  }

  /// 有新输出：回滚需要重写，工作目录也可能变了
  fn note_output(&mut self) {
    self.generation += 1;
    self.last_output = Instant::now();
    self.cwd.note_output();
  }

  /// 每轮调用：空闲写回 + 定期采样工作目录。`persist_allowed` 为假时
  /// 跳过写盘（ADR-049：未灌入恢复内容的模型不能覆盖回滚文件），
  /// `persist_wait` 同步不排写盘唤醒，保证两者对「是否到期」判断一致。
  /// 返回本次新发布的目录（PEB 采样路径），供链接目录跟随。
  fn tick(
    &mut self,
    terminal: &mut TerminalModel,
    control: &Sender<ControlEvent>,
    persist_allowed: bool,
  ) -> Option<PathBuf> {
    let now = Instant::now();
    let persist_due = self.persist_wait(persist_allowed).is_some_and(|wait| wait.is_zero());
    if persist_due && let Some(path) = &self.path {
      // 尽力而为的旁路：写失败保留上一份文件并退避一个空闲周期再试（推进
      // last_output，避免 next_wakeup 返回 0 空转）；写失败曾无声退避、回滚
      // 丢失无从排查——进入失败段只告警一次（见 persist_warned），io 错误
      // 文本足以定位，路径不进日志（ADR-075 修订段）
      let result = match self.kind {
        ScrollbackKind::Transcript => scrollback::persist(path, terminal, self.max_lines),
        ScrollbackKind::Snapshot => scrollback::persist_snapshot(path, terminal),
      };
      match result {
        Ok(()) => {
          self.saved_generation = self.generation;
          self.persist_warned = false;
          // RS-17 互斥：本格的新文件落定后，另一后端的旧文件清掉
          if let Some(stale) = self.stale.take() {
            scrollback::remove(&stale);
          }
        }
        Err(error) => {
          if !self.persist_warned {
            log::warn!(target: "zhimaterm_session", "scrollback.persist_failed error={error:#}");
            self.persist_warned = true;
          }
          self.last_output = Instant::now();
        }
      }
    }
    self.cwd.tick(now, control)
  }
}

/// 把一次 reader 事件喂给终端，返回（数据流是否结束，是否有新内容，
/// 链接目录是否变化）。第三项与内容分开：OSC 7 可能被完全剥掉，但目录
/// 换了仍要让帧前重校验重解析同一格。
/// OSC 7577 与 OSC 7 都在进 VT 核心前被剥掉：前者是旁路信号，不参与网格
/// 渲染；后者解析出的目录交给回滚状态上报（本地格才有该状态），并跟随
/// 进链接目录（`link_dir_allowed` 见 UX-14）。
fn absorb(
  event: ReaderEvent,
  terminal: &mut TerminalModel,
  agent_resume: &mut AgentResumeState,
  cwd_reports: &mut CwdIntegrationState,
  scrollback: &mut Option<ScrollbackState>,
  control: &Sender<ControlEvent>,
  link_dir_allowed: bool,
) -> Result<(bool, bool, bool)> {
  match event {
    ReaderEvent::Data(bytes) => {
      let bytes = agent_resume.filter(Cow::Borrowed(&bytes), control);
      let (bytes, cwds) = cwd_reports.filter(bytes);
      let mut link_directory_changed = false;
      if let Some(state) = scrollback.as_mut() {
        for cwd in cwds {
          if let Some(published) = state.report_osc7(cwd, control) {
            apply_link_directory(terminal, link_dir_allowed, Some(&published));
            link_directory_changed |= link_dir_allowed;
          }
        }
      }
      if bytes.is_empty() {
        return Ok((false, false, link_directory_changed));
      }
      terminal.advance(&bytes);
      Ok((false, true, link_directory_changed))
    }
    ReaderEvent::Eof => Ok((true, false, false)),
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
  history: usize,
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
    SessionCommand::SetTheme(new_scheme) => {
      // worker 记下当前主题（会话选项的唯一所有者）：快照门换入重建的
      // 模型时要带着它（RS-14），主题不因恢复路径回默认
      state.options.scheme = Some(Arc::clone(&new_scheme));
      terminal.set_scheme(Arc::clone(&new_scheme));
      // 明暗上报（CORE-25）：背景亮度折算明暗，COLOR_SCHEME 查询的应答与
      // 2031 开启时的主动上报都以它为输入
      let dark = is_dark_scheme(&new_scheme);
      terminal.set_color_scheme_dark(dark);
      Ok(CommandOutcome {
        closing: false,
        dirty: true,
      })
    }
    // 命令标记导航（CORE-24 / UX-39–43）：模型内部滚视口，不写字节；
    // 无标记或备用屏时是空操作
    SessionCommand::JumpMark { direction } => Ok(CommandOutcome {
      closing: false,
      dirty: handle_jump_mark(terminal, direction),
    }),
    SessionCommand::HoverCell { column, row } => Ok(CommandOutcome {
      closing: false,
      dirty: handle_hover_cell(terminal, state, control, column, row),
    }),
    SessionCommand::DragSelection {
      column,
      row,
      side,
      overshoot,
    } => {
      let (report, dirty) = drag_selection_action(terminal, state, column, row, side, overshoot);
      if let Some(bytes) = report {
        write_bytes(writer, &bytes)?;
      }
      Ok(CommandOutcome { closing: false, dirty })
    }
    SessionCommand::SetParams(params) => {
      state.options.option_as_alt = params.option_as_alt;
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
    // 运行中开关回滚（ADR-039）：只动写盘路径，不动网格。Some 的路径是
    // 命名契约里的 `<编号>.log`（`file_for`），快照会话换算成自己的落点
    //（`with_extension` 对已是 `.snapshot` 的路径幂等）
    SessionCommand::SetScrollback(path) => {
      if let Some(state) = scrollback.as_mut() {
        let effective = path.map(|path| match state.kind {
          ScrollbackKind::Snapshot => scrollback::snapshot_file_of(&path),
          ScrollbackKind::Transcript => path,
        });
        state.set_path(effective);
      }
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
          apply_resize(geometry, transport, terminal, state, restore_hold, history)?;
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

/// 命令标记导航（CORE-24 / UX-39–43）：模型内部滚视口，不写字节。
/// 返回视口是否移动（无标记或备用屏时是空操作，alacritty 恒 false）。
fn handle_jump_mark(terminal: &mut TerminalModel, direction: zhimaterm_terminal::MarkDirection) -> bool {
  terminal.jump_mark(direction)
}

/// 悬停链接查询（UX-10–17 的 worker 半边）：解析归终端模型（相对路径的
/// 存在性检查只在悬停时发生）。去重口径按（格, 结果）：同格同结果不重发；
/// 换格必发——同一 token 内换格结果不变，只按结果去重会让新格等不到
/// 回报（视图换格即清空）；唯一例外是前后皆 None 的空白移动，没有可见
/// 效应也不需要回报纠正，不发，但格仍要记住供帧前重校验。返回是否有
/// 新结果（置脏）。
fn handle_hover_cell(
  terminal: &mut TerminalModel,
  state: &mut SessionState,
  control: &Sender<ControlEvent>,
  column: usize,
  row: usize,
) -> bool {
  let report = HoveredLink {
    cell: (column, row),
    link: terminal.link_at(column, row),
  };
  let same_cell_same_result = state.hovered_link.as_ref() == Some(&report);
  // 空白区内的移动：上一回报与本次都是 None，不重发
  let blank_move = report.link.is_none() && state.hovered_link.as_ref().is_some_and(|last| last.link.is_none());
  state.hovered_link = Some(report.clone());
  if same_cell_same_result || blank_move {
    return false;
  }
  emit_control(control, ControlEvent::HoveredLink(report));
  true
}

/// 帧前重校验（UX-10–17 的 worker 半边）：输出、resize、滚动或 cwd 变化
/// 都可能让同一格从链接变成非链接（或换目标），而视图只在格变化时重新
/// 查询。用最后查询格按当前终端重解析；只有结果变化才回报，格本身不动。
/// 返回是否改变了上一回报（置脏）。
fn revalidate_hovered_link(
  terminal: &mut TerminalModel,
  state: &mut SessionState,
  control: &Sender<ControlEvent>,
) -> bool {
  let Some(previous) = state.hovered_link.as_ref() else {
    return false;
  };
  let cell = previous.cell;
  let link = terminal.link_at(cell.0, cell.1);
  if link == previous.link {
    return false;
  }
  let report = HoveredLink { cell, link };
  state.hovered_link = Some(report.clone());
  emit_control(control, ControlEvent::HoveredLink(report));
  true
}

/// 拖选延伸的归属裁决（CORE-11/12 的生产入口）：本地选区手势进行中
/// （含程序接管时的 Shift 旁路）→ 本地延伸 + 边缘滚动；否则程序接管
/// 鼠标时这条命令等价于「左键按住的移动」，按 `Mouse(Motion)` 的同一条
/// 上报路径出字节（格坐标已被视图钳制到网格内，overshoot 是本地视口
/// 概念、上报时丢弃），程序才不会在拖出上下边缘时丢移动事件。返回
/// （给程序的上报字节，本地置脏）。
fn drag_selection_action(
  terminal: &mut TerminalModel,
  state: &SessionState,
  column: usize,
  row: usize,
  side: zhimaterm_base::input::CellSide,
  overshoot: Option<zhimaterm_terminal::VerticalOvershoot>,
) -> (Option<Vec<u8>>, bool) {
  if !state.selecting && terminal.wants_mouse() {
    let gesture = MouseGesture {
      action: MouseAction::Motion(Some(MouseButton::Left)),
      column,
      row,
      side,
      modifiers: GestureModifiers::default(),
    };
    let report = match terminal.dispatch_mouse(&gesture) {
      MouseDispatch::Program(bytes) => (!bytes.is_empty()).then_some(bytes),
      // wants_mouse 时不走本地分支；真发生（模式刚被程序关掉）按无动作处理
      MouseDispatch::Local => None,
    };
    (report, false)
  } else {
    terminal.extend_selection_over(column, row, side, overshoot);
    // 置脏无条件：越界拖动在延伸选区的同时还滚动视口，两者都随下一帧到达
    (None, true)
  }
}

/// 相对路径识别目录的会话侧维护（UX-14/15）：目录跟随会话当前目录，
/// 目录变化清空模型里的存在性缓存。WSL 会话不开放（`allowed` 为
/// 假），识别目录保持 None——子系统路径不是本地文件，识别只会误报。
fn apply_link_directory(terminal: &mut TerminalModel, allowed: bool, cwd: Option<&std::path::Path>) {
  if allowed {
    terminal.set_link_directory(cwd.map(std::path::Path::to_path_buf));
  }
}

/// OSC 7 扫描器的装设条件（CORE-21/21b、总纲 D2）：只有 alacritty +
/// 设置开启才装。ghostty 核心原生解析 OSC 7（PWD 回调产出
/// `Cwd` 请求），不受该设置控制。
fn osc7_scanner_enabled(cwd_integration: bool, backend: BackendKind) -> bool {
  cwd_integration && backend == BackendKind::Alacritty
}

/// 核心自报的工作目录（CORE-21/21b 的 worker 半边）：交 cwd
/// 状态机（去重 + 停 PEB 采样）并跟随进链接目录；返回是否本地链接目录
/// 换了（供帧前重校验置脏）。WSL 的路径不走这里
/// （扫描器按后端关，核心 PWD 之外无来源）。
fn handle_cwd_request(
  path: PathBuf,
  link_dir_allowed: bool,
  scrollback: &mut Option<ScrollbackState>,
  terminal: &mut TerminalModel,
  control: &Sender<ControlEvent>,
) -> bool {
  if let Some(state) = scrollback.as_mut()
    && let Some(published) = state.report_osc7(path, control)
  {
    apply_link_directory(terminal, link_dir_allowed, Some(&published));
    return link_dir_allowed;
  }
  false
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

/// 主题明暗的折算（CORE-25）：背景色的相对亮度（WCAG 公式）低于一半算
/// 深色。COLOR_SCHEME 查询应答与 2031 上报共用这一个判定。
fn is_dark_scheme(scheme: &zhimaterm_base::theme::ColorScheme) -> bool {
  let [r, g, b] = [
    ((scheme.background >> 16) & 0xff) as f64 / 255.0,
    ((scheme.background >> 8) & 0xff) as f64 / 255.0,
    (scheme.background & 0xff) as f64 / 255.0,
  ];
  let channel = |value: f64| {
    if value <= 0.03928 {
      value / 12.92
    } else {
      ((value + 0.055) / 1.055).powf(2.4)
    }
  };
  let luminance = 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
  luminance < 0.5
}

/// 请求应答策略的动作面：写回 PTY 的应答（含程序要的字节直通）、交给 UI
/// 的控制事件，或需要会话状态裁决的工作目录上报。返回序即写入序。
enum RequestAction {
  Pty(String),
  Control(ControlEvent),
  /// 前台程序自报的工作目录（OSC 7 经核心 PWD，CORE-21）：本地会话转
  /// `CwdChanged`（走 cwd 状态机的去重与采样停用）；WSL 的路径
  /// 只用于标题、不发 CwdChanged（CORE-21b）。
  Cwd(PathBuf),
}

/// terminal 的 OSC 22 形状 → session 的指针形状（一一对应；映射到
/// 视图层光标样式与未知形状的回落归视图，阶段 2）。
fn map_pointer_shape(shape: zhimaterm_terminal::PointerShape) -> PointerShape {
  use zhimaterm_terminal::PointerShape as From;
  match shape {
    From::Default => PointerShape::Arrow,
    From::Text => PointerShape::Text,
    From::Pointer => PointerShape::Pointer,
    From::Wait => PointerShape::Wait,
    From::Progress => PointerShape::Progress,
    From::Help => PointerShape::Help,
    From::ContextMenu => PointerShape::ContextMenu,
    From::Cell => PointerShape::Cell,
    From::Crosshair => PointerShape::Crosshair,
    From::VerticalText => PointerShape::VerticalText,
    From::Alias => PointerShape::Alias,
    From::Copy => PointerShape::Copy,
    From::Move => PointerShape::Move,
    From::NoDrop => PointerShape::NoDrop,
    From::NotAllowed => PointerShape::NotAllowed,
    From::Grab => PointerShape::Grab,
    From::Grabbing => PointerShape::Grabbing,
    From::AllScroll => PointerShape::AllScroll,
    From::ColResize => PointerShape::ColResize,
    From::RowResize => PointerShape::RowResize,
    From::NResize => PointerShape::NResize,
    From::EResize => PointerShape::EResize,
    From::SResize => PointerShape::SResize,
    From::WResize => PointerShape::WResize,
    From::NEResize => PointerShape::NEResize,
    From::NWResize => PointerShape::NWResize,
    From::SEResize => PointerShape::SEResize,
    From::SWResize => PointerShape::SWResize,
    From::EWResize => PointerShape::EWResize,
    From::NSResize => PointerShape::NSResize,
    From::NESWResize => PointerShape::NESWResize,
    From::NWSEResize => PointerShape::NWSEResize,
    From::ZoomIn => PointerShape::ZoomIn,
    From::ZoomOut => PointerShape::ZoomOut,
  }
}

/// 核心请求的分派（GLOSSARY「查询应答」）：纯决策无头可测——喂 `TermRequest`
/// 变体断言动作。查询应答按请求序产出：应答字节由各后端原生产生、经
/// `PtyWrite` 直写，CSI 14t 在 [`text_area_size_reply`] 单点拼装；鼠标指针
/// 形状按程序是否接管鼠标折算（alacritty 的 MouseCursorDirty 路径），
/// ghostty 的 OSC 22 形状一一映射。`boot_title` 是 ConPTY 的开机标题（见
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
      // 程序接管鼠标后指针用箭头，否则提示可以选择文本（alacritty 会话
      // 与 ghostty 会话的鼠标开关变化都走这条）
      TermRequest::MouseCursorDirty => RequestAction::Control(ControlEvent::Pointer(if terminal.wants_mouse() {
        PointerShape::Arrow
      } else {
        PointerShape::Text
      })),
      // OSC 22（CORE-26）：ghostty 会话的形状集合直通
      TermRequest::PointerShape(shape) => RequestAction::Control(ControlEvent::Pointer(map_pointer_shape(shape))),
      // 通知 / 进度 / 命令标记（CORE-22–24）：ghostty 会话产出
      TermRequest::Notify { title, body } => RequestAction::Control(ControlEvent::Notify { title, body }),
      TermRequest::Progress(state) => RequestAction::Control(ControlEvent::Progress(match state {
        zhimaterm_terminal::ProgressState::Remove => ProgressState::Remove,
        zhimaterm_terminal::ProgressState::Set { percent } => ProgressState::Set { percent },
        zhimaterm_terminal::ProgressState::Error { percent } => ProgressState::Error { percent },
        zhimaterm_terminal::ProgressState::Indefinite => ProgressState::Indefinite,
        zhimaterm_terminal::ProgressState::Pause { percent } => ProgressState::Pause { percent },
      })),
      TermRequest::CommandMarks(marks) => {
        let marks: std::sync::Arc<[CommandMark]> = marks
          .iter()
          .map(|mark| CommandMark {
            line: mark.line,
            kind: match mark.kind {
              zhimaterm_terminal::CommandMarkKind::PromptStart => CommandMarkKind::PromptStart,
              zhimaterm_terminal::CommandMarkKind::InputStart => CommandMarkKind::InputStart,
              zhimaterm_terminal::CommandMarkKind::CommandStart => CommandMarkKind::CommandStart,
              zhimaterm_terminal::CommandMarkKind::CommandEnd => CommandMarkKind::CommandEnd,
            },
            command: mark.command.clone(),
            exit_code: mark.exit_code,
          })
          .collect();
        RequestAction::Control(ControlEvent::CommandMarks(marks))
      }
      // 工作目录（CORE-21）：WSL 与宿主的裁决在主循环（需要会话类型）
      TermRequest::Cwd(path) => RequestAction::Cwd(path),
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
  terminal: &mut TerminalModel,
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
    let result = match state.kind {
      ScrollbackKind::Transcript => scrollback::persist(path, terminal, state.max_lines),
      ScrollbackKind::Snapshot => scrollback::persist_snapshot(path, terminal),
    };
    if let Err(error) = result {
      log::warn!(target: "zhimaterm_session", "scrollback.persist_failed error={error:#}");
    } else if let Some(stale) = &state.stale {
      // RS-17 互斥：退出补写落定后同样清掉另一后端的旧文件
      scrollback::remove(stale);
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
  use super::{
    AnimationScheduler, RESIZE_QUIET, ResizeGate, RestoreHold, SCROLLBACK_IDLE, ScrollbackKind, ScrollbackState,
    advance_restore_hold,
  };
  use super::{
    COMPRESS_BATCH_INTERVAL, COMPRESS_IDLE_TRIGGER, CWD_SAMPLE_INTERVAL, CompressionScheduler, CwdSource,
    handle_cwd_request, osc7_scanner_enabled,
  };
  use super::{
    RequestAction, SessionOptions, SessionState, apply_local_mouse, new_terminal, plan_requests, pour_snapshot_hold,
    restore_poured, scrollback_paths_for,
  };
  use crate::{CommandMarkKind, ControlEvent, HoveredLink, PointerShape, ProgressState, SessionCommand, StartupSize};
  use smol::channel::bounded;
  use std::borrow::Cow;
  use std::sync::Arc;
  use std::sync::mpsc;
  use std::time::{Duration, Instant};
  use zhimaterm_base::input::{CellSide, GestureModifiers, MouseAction, MouseButton, MouseGesture, WheelDirection};
  use zhimaterm_terminal::CompressionStep;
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

  /// CORE-22–24/26 的映射矩阵（worker 半边）：ghostty 核心原生的通知 /
  /// 进度 / 命令标记 / 指针形状请求逐一到控制事件；Cwd 请求原样保留给
  /// 主循环裁决（宿主转 CwdChanged，WSL 不消费子系统路径）。
  #[test]
  fn plan_requests_maps_the_native_ghostty_variants() {
    let terminal = TerminalModel::with_backend(BackendKind::Ghostty, 40, 4, 100);
    let actions = plan_requests(
      vec![
        TermRequest::Notify {
          title: "deploy".into(),
          body: "done".into(),
        },
        TermRequest::Progress(zhimaterm_terminal::ProgressState::Set { percent: Some(50) }),
        TermRequest::CommandMarks(
          vec![zhimaterm_terminal::CommandMark {
            line: 3,
            kind: zhimaterm_terminal::CommandMarkKind::PromptStart,
            command: None,
            exit_code: Some(0),
          }]
          .into(),
        ),
        TermRequest::PointerShape(zhimaterm_terminal::PointerShape::Pointer),
        TermRequest::Cwd(std::path::PathBuf::from("/home/tester/proj")),
      ],
      &terminal,
      (8, 16),
      None,
    );
    let mut actions = actions.into_iter();
    assert!(matches!(
      actions.next(),
      Some(RequestAction::Control(ControlEvent::Notify { title, body })) if title == "deploy" && body == "done"
    ));
    assert!(matches!(
      actions.next(),
      Some(RequestAction::Control(ControlEvent::Progress(ProgressState::Set {
        percent: Some(50)
      })))
    ));
    assert!(matches!(
      actions.next(),
      Some(RequestAction::Control(ControlEvent::CommandMarks(marks)))
        if marks.len() == 1
          && marks[0].line == 3
          && marks[0].kind == CommandMarkKind::PromptStart
          && marks[0].exit_code == Some(0)
    ));
    assert!(matches!(
      actions.next(),
      Some(RequestAction::Control(ControlEvent::Pointer(PointerShape::Pointer)))
    ));
    assert!(matches!(
      actions.next(),
      Some(RequestAction::Cwd(path)) if path == std::path::Path::new("/home/tester/proj")
    ));
  }

  /// ConPTY 开机标题过滤（ADR-053）：等值（含首尾空白）降级为重置——conhost
  /// 把控制台标题初始化为 spawn 的 exe 路径并经 OSC 0 上报，是基础设施默认值
  /// 而非前台程序设置的标题；程序显式设回同一串（vim 还原进入前标题）同此。
  /// 其余标题原样透传，无开机标题的平台（Unix/WSL）行为不变。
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
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    tx.try_send(SessionCommand::Focus(true)).unwrap();
    tx.try_send(resize(96, 30)).unwrap();
    tx.try_send(resize(120, 40)).unwrap();

    let startup = wait_startup_size(
      &rx,
      &shutdown_rx,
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
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    tx.try_send(SessionCommand::Focus(false)).unwrap();

    let startup = wait_startup_size(
      &rx,
      &shutdown_rx,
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
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    tx.try_send(SessionCommand::Close).unwrap();
    assert!(
      wait_startup_size(
        &rx,
        &shutdown_rx,
        StartupSize::AwaitLayout { fallback: (50, 20) },
        Duration::from_secs(1)
      )
      .is_none()
    );
  }

  /// 关闭唤醒必须能打断尺寸等待，不依赖命令队列里是否有 Close。
  #[test]
  fn shutdown_wakes_the_startup_wait() {
    let (_tx, rx) = bounded(16);
    let (shutdown_tx, shutdown_rx) = bounded(1);
    let sender = std::thread::spawn(move || {
      std::thread::sleep(Duration::from_millis(10));
      shutdown_tx.try_send(()).expect("关闭通道此时为空");
    });

    assert!(
      wait_startup_size(
        &rx,
        &shutdown_rx,
        StartupSize::AwaitLayout { fallback: (50, 20) },
        Duration::from_secs(1)
      )
      .is_none()
    );
    sender.join().expect("关闭唤醒线程应正常结束");
  }

  /// Fixed 是权威尺寸：不经等待，也不吞队列里的命令（留给主循环排空）。
  #[test]
  fn fixed_size_skips_the_wait_and_leaves_the_queue_untouched() {
    let (tx, rx) = bounded(16);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    tx.try_send(resize(10, 5)).unwrap();

    let startup =
      wait_startup_size(&rx, &shutdown_rx, StartupSize::Fixed(80, 24), Duration::from_secs(1)).expect("Fixed 直接就绪");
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
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    tx.try_send(resize(120, 40)).unwrap();
    let startup = wait_startup_size(
      &rx,
      &shutdown_rx,
      StartupSize::AwaitLayout { fallback: (96, 30) },
      Duration::from_secs(1),
    )
    .expect("有 Resize 即就绪");
    assert!(startup.size_trusted, "Resize 报的尺寸可信");

    let (_tx, rx) = bounded(16);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let startup = wait_startup_size(
      &rx,
      &shutdown_rx,
      StartupSize::AwaitLayout { fallback: (96, 30) },
      Duration::from_millis(5),
    )
    .expect("超时走兜底而不是关闭");
    assert!(!startup.size_trusted, "超时兜底的尺寸不可信");

    let (_tx, rx) = bounded(16);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let startup = wait_startup_size(&rx, &shutdown_rx, StartupSize::Fixed(80, 24), Duration::from_millis(5))
      .expect("Fixed 直接就绪");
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

    let mut state = ScrollbackState::new(Some(path.clone()), None, ScrollbackKind::Transcript, None, 100);
    terminal.advance(b"recorded\r\n");
    state.note_output();
    state.last_output = idle();
    let _ = state.tick(&mut terminal, &control, true);
    assert!(std::fs::read_to_string(&path).unwrap().contains("recorded"));

    // 关掉：文件立即删除，再有输出也不写
    state.set_path(None);
    assert!(!path.exists(), "关掉记录即删本格文件");
    terminal.advance(b"while off\r\n");
    state.note_output();
    state.last_output = idle();
    let _ = state.tick(&mut terminal, &control, true);
    assert!(!path.exists(), "关闭态不再写盘");
    assert!(state.next_wakeup(true).is_none(), "关闭态不排写盘定时器");

    // 重新打开：新输出触发写盘，当前回滚整体落一次
    state.set_path(Some(path.clone()));
    terminal.advance(b"re-enabled\r\n");
    state.note_output();
    state.last_output = idle();
    let _ = state.tick(&mut terminal, &control, true);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("re-enabled"));
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 恢复门控关闭（ADR-049 Pending）期间不得排写盘唤醒：门控只由 Resize
  /// 命令打开，排定时器会因 last_output 不推进而返回 0 延时，worker 满核
  /// 空转。回归点：非活跃 tab 拿不到首帧 Resize，恢复工作区时全部停在
  /// Pending，每个非活跃本地格各占满一核。
  #[test]
  fn pending_restore_gate_does_not_spin_scrollback_wakeups() {
    let dir = temp_dir("gate-spin");
    let path = dir.join("1.log");
    let (control, _events) = bounded(8);
    let mut terminal = TerminalModel::new(40, 8);
    terminal.advance(b"pending output\r\n");
    let mut state = ScrollbackState::new(Some(path.clone()), None, ScrollbackKind::Transcript, None, 100);
    state.note_output();
    state.last_output = Instant::now()
      .checked_sub(SCROLLBACK_IDLE + Duration::from_millis(1))
      .unwrap();

    // 门控关闭：到点也不写、不排下一次写盘唤醒
    let _ = state.tick(&mut terminal, &control, false);
    assert!(!path.exists(), "门控未开不得写盘");
    assert!(
      state.next_wakeup(false).is_none(),
      "门控关闭时不得返回已到期唤醒（0 延时自旋）"
    );

    // 门控打开（Resize 已灌入）：到点立即写，写完不再排唤醒
    assert!(state.next_wakeup(true).is_some(), "门控打开后到点应排一次写盘");
    let _ = state.tick(&mut terminal, &control, true);
    assert!(path.exists(), "门控打开后到点应写盘");
    assert!(state.next_wakeup(true).is_none(), "写完不再排唤醒");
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
    let mut state = ScrollbackState::new(None, None, ScrollbackKind::Transcript, Some(std::process::id()), 100);
    assert!(state.next_wakeup(true).is_some(), "PEB 来源启动时先安排一次采样");

    let _ = state.report_osc7(dir.clone(), &tx);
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
    assert!(state.next_wakeup(true).is_none(), "OSC 7 接管后不再排 PEB 采样定时器");

    let _ = state.report_osc7(dir, &tx);
    assert!(rx.try_recv().is_err(), "相同目录不重复上报");
  }

  /// PEB 来源的唤醒契约：启动先采一次；新输出后重排一次且间隔未到不返回
  /// 0 延时；到点采样后清 pending，空闲 shell 不再醒来。
  #[test]
  fn peb_cwd_sampling_has_exactly_one_wakeup_per_output() {
    let (tx, _rx) = bounded(8);
    let mut state = ScrollbackState::new(None, None, ScrollbackKind::Transcript, Some(std::process::id()), 100);
    let mut terminal = TerminalModel::new(20, 4);

    assert!(state.next_wakeup(true).is_some(), "启动即排第一次采样");
    let _ = state.tick(&mut terminal, &tx, true);
    assert!(state.next_wakeup(true).is_none(), "采样后没有新输出就不再醒来");

    state.note_output();
    let wait = state.next_wakeup(true).expect("新输出应重新排采样");
    assert!(wait > Duration::ZERO, "采样间隔未到前不能返回 0");

    // 把上次采样时刻推回一个完整间隔，模拟到期（不 sleep 2 秒）
    if let CwdSource::Peb { last_sample, .. } = &mut state.cwd.source {
      *last_sample = Instant::now()
        .checked_sub(CWD_SAMPLE_INTERVAL + Duration::from_millis(1))
        .unwrap();
    }
    assert_eq!(state.next_wakeup(true), Some(Duration::ZERO), "到点后叫醒 tick 采样");
    let _ = state.tick(&mut terminal, &tx, true);
    assert!(state.next_wakeup(true).is_none(), "采完即停，不排 0 延时唤醒");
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

  /// CORE-21/21b 的边界矩阵（映射名 `core_pwd_respects_setting_and_remote_boundaries`）：
  /// OSC 7 扫描器只装在 alacritty + 设置开启的会话上；ghostty 用核心
  /// 原生 PWD、不受该设置控制（扫描器永不装，`Cwd` 请求照常处理）。WSL 的
  /// 不发由结构保证：transport 对 WSL 格不给 shell_pid（PEB 来源缺席），
  /// 扫描器又按后端/设置装。
  #[test]
  fn core_pwd_respects_setting_and_remote_boundaries() {
    // 装设矩阵：只有 alacritty + 设置开启
    assert!(osc7_scanner_enabled(true, BackendKind::Alacritty));
    assert!(!osc7_scanner_enabled(false, BackendKind::Alacritty), "设置关闭不装");
    assert!(
      !osc7_scanner_enabled(true, BackendKind::Ghostty),
      "ghostty 用核心原生 PWD，不受设置控制"
    );
    assert!(
      !osc7_scanner_enabled(false, BackendKind::Ghostty),
      "ghostty 与设置开关无关"
    );

    // 核心自报 cwd 的消费：CwdChanged + 链接目录跟随
    let dir = temp_dir("core-pwd-boundary");
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 4, (8, 16)), 100);
    let mut state = SessionState::default();
    let mut scrollback = Some(ScrollbackState::new(None, None, ScrollbackKind::Snapshot, None, 100));
    let (control, events) = bounded(8);

    handle_cwd_request(dir.clone(), true, &mut scrollback, &mut terminal, &control);
    assert!(
      matches!(events.try_recv(), Ok(ControlEvent::CwdChanged(_))),
      "本地会话应发 CwdChanged"
    );
    handle_cwd_request(dir.clone(), true, &mut scrollback, &mut terminal, &control);
    assert!(events.try_recv().is_err(), "相同目录去重");
    // 目录已跟随：悬停解析按该目录工作
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    terminal.advance(b"see a.txt\r\n");
    let dirty = super::handle_hover_cell(&mut terminal, &mut state, &control, 5, 0);
    assert!(dirty);
    assert!(matches!(
      events.try_recv(),
      Ok(ControlEvent::HoveredLink(HoveredLink {
        cell: (5, 0),
        link: Some(zhimaterm_terminal::TerminalLink::FilePath { .. }),
      }))
    ));
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// JumpMark 处理经 worker 生效（UX-39/40 的 worker 半边）：ghostty 会话
  /// 视口随标记滚动并置脏。
  #[test]
  fn jump_mark_command_moves_the_viewport_through_the_worker() {
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 4, (8, 16)), 100);
    terminal.advance(b"\x1b]133;A\x07prompt> \x1b]133;B\x07\x1b]133;C\x07\x1b]133;D;0\x07output\r\n");
    for index in 0..20 {
      terminal.advance(format!("out {index}\r\n").as_bytes());
    }
    terminal.scroll(10);
    let offset_before = terminal.display_offset();

    let moved = super::handle_jump_mark(&mut terminal, zhimaterm_terminal::MarkDirection::Previous);
    assert!(moved, "视口移动应置脏");
    assert!(terminal.display_offset() > offset_before, "滚到更早的提示符");
  }

  /// alacritty 会话的 JumpMark 无动作（UX-43 的 worker 半边）：视口不动、
  /// 不置脏。
  #[test]
  fn alacritty_jump_mark_command_is_a_noop_in_the_worker() {
    let mut terminal = new_terminal(BackendKind::Alacritty, (40, 4, (8, 16)), 100);
    terminal.advance(b"plain output\r\n");
    terminal.scroll(5);
    let offset_before = terminal.display_offset();
    let moved = super::handle_jump_mark(&mut terminal, zhimaterm_terminal::MarkDirection::Previous);
    assert!(!moved, "无动作不置脏");
    assert_eq!(terminal.display_offset(), offset_before, "视口不动");
  }

  /// HoverCell → HoveredLink 的去重与目录失效（UX-10/15/16 的 worker 半边）：
  /// 同一结果只发一次；悬停点变化后重发；目录变化使旧结果失效后按新目录
  /// 重发。存在性检查只在悬停时做（link_at 的契约）。
  #[test]
  fn hovered_link_is_emitted_once_per_change_and_follows_the_directory() {
    let dir = temp_dir("hover-link");
    std::fs::write(dir.join("a.txt"), "x").expect("写存在性探针文件");
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 4, (8, 16)), 100);
    terminal.advance(b"see a.txt and b.txt\r\n");
    let mut state = SessionState::default();

    // 通过 worker 的目录维护入口给会话当前目录（本地会话）
    let (control, events) = bounded(8);
    {
      let mut scrollback = super::ScrollbackState::new(None, None, ScrollbackKind::Snapshot, None, 100);
      let published = scrollback.report_osc7(dir.clone(), &control);
      super::apply_link_directory(&mut terminal, true, published.as_deref());
    }
    // 目录维护入口先发过一条 CwdChanged，断言前收掉
    assert!(matches!(events.try_recv(), Ok(ControlEvent::CwdChanged(_))));

    // 第 5 列落在 "a.txt" 内：首次悬停发出链接
    let dirty = super::handle_hover_cell(&mut terminal, &mut state, &control, 5, 0);
    assert!(dirty, "悬停出链接要置脏（悬停下划线随帧到达）");
    let ControlEvent::HoveredLink(report) = events.try_recv().expect("首次悬停应发一条") else {
      panic!("应是 HoveredLink");
    };
    assert_eq!(report.cell, (5, 0));
    let Some(zhimaterm_terminal::TerminalLink::FilePath { path, line, .. }) = &report.link else {
      panic!("相对路径应是 FilePath：{}", report.link.is_some());
    };
    assert_eq!(path.as_ref(), "a.txt");
    assert_eq!(*line, None);

    // 同一处再悬停：结果不变，不发
    let dirty = super::handle_hover_cell(&mut terminal, &mut state, &control, 5, 0);
    assert!(!dirty, "去重：同一结果不重发也不置脏");
    assert!(events.try_recv().is_err());

    // 同一 token 内换格（"a.txt" 跨第 4–8 列）：结果不变，但**换格必发**——
    // 视图换格即清空，不重发会让新格的下划线与手型消失
    let dirty = super::handle_hover_cell(&mut terminal, &mut state, &control, 6, 0);
    assert!(dirty, "换格同结果也要重发");
    let ControlEvent::HoveredLink(same) = events.try_recv().expect("换格应重发一条") else {
      panic!("应是 HoveredLink");
    };
    assert_eq!(same.cell, (6, 0), "迟到处理时也必须保留查询时的格坐标");
    assert!(
      matches!(&same.link, Some(zhimaterm_terminal::TerminalLink::FilePath { path, .. }) if path.as_ref() == "a.txt"),
      "仍是同一 token 的链接：{same:?}"
    );

    // 目录失效（UX-15）：切到没有 a.txt 的目录后，同一格从链接变 None，要发
    let empty = temp_dir("hover-link-empty");
    let mut scrollback = super::ScrollbackState::new(None, None, ScrollbackKind::Snapshot, None, 100);
    let published = scrollback.report_osc7(empty.clone(), &control);
    super::apply_link_directory(&mut terminal, true, published.as_deref());
    assert!(matches!(events.try_recv(), Ok(ControlEvent::CwdChanged(_))));
    let dirty = super::handle_hover_cell(&mut terminal, &mut state, &control, 5, 0);
    assert!(dirty);
    let ControlEvent::HoveredLink(report) = events.try_recv().expect("目录变化后应重发") else {
      panic!("应是 HoveredLink");
    };
    assert_eq!(report.cell, (5, 0));
    assert!(report.link.is_none(), "目录变化后旧链接失效");

    // 同为 None 的结果不再重发（None→None 不是变化）
    // 换格 + 前后皆 None：空白区移动不重发（视图换格即自清，回报无可见效应）
    let dirty = super::handle_hover_cell(&mut terminal, &mut state, &control, 30, 0);
    assert!(!dirty);
    assert!(events.try_recv().is_err());
    assert_eq!(
      state.hovered_link.as_ref().map(|report| report.cell),
      Some((30, 0)),
      "空白移动不回报，但重校验仍要用最后查询格"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&empty);
  }

  /// WSL 会话不识别相对路径（UX-14 的 worker 半边）：目录维护被禁用时
  /// link 目录保持 None，悬停恒不产生链接。
  #[test]
  fn remote_sessions_get_no_relative_path_directory() {
    let dir = temp_dir("hover-remote");
    std::fs::write(dir.join("a.txt"), "x").expect("写存在性探针文件");
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 4, (8, 16)), 100);
    terminal.advance(b"see a.txt\r\n");
    let mut state = SessionState::default();
    let (control, events) = bounded(8);
    let mut scrollback = super::ScrollbackState::new(None, None, ScrollbackKind::Snapshot, None, 100);
    let published = scrollback.report_osc7(dir.clone(), &control);
    super::apply_link_directory(&mut terminal, false, published.as_deref());
    assert!(matches!(events.try_recv(), Ok(ControlEvent::CwdChanged(_))));

    let dirty = super::handle_hover_cell(&mut terminal, &mut state, &control, 5, 0);
    assert!(dirty);
    let ControlEvent::HoveredLink(report) = events.try_recv().expect("远端会话也应回报 None") else {
      panic!("应是 HoveredLink");
    };
    assert_eq!(report.cell, (5, 0));
    assert!(report.link.is_none(), "远端会话悬停不成链");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 悬停回报是排队后才被视图消费的：旧格的结果即使晚到，也必须带着
  /// 产生它的格坐标，视图才能拒绝把它挪到新格上。
  #[test]
  fn delayed_hovered_link_keeps_the_cell_that_produced_it() {
    let dir = temp_dir("hover-late-cell");
    std::fs::write(dir.join("a.txt"), "x").expect("写 a.txt");
    std::fs::write(dir.join("b.txt"), "x").expect("写 b.txt");
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 4, (8, 16)), 100);
    terminal.advance(b"see a.txt and b.txt\r\n");
    let mut state = SessionState::default();
    let (control, events) = bounded(8);
    {
      let mut scrollback = super::ScrollbackState::new(None, None, ScrollbackKind::Snapshot, None, 100);
      let published = scrollback.report_osc7(dir.clone(), &control);
      super::apply_link_directory(&mut terminal, true, published.as_deref());
    }
    assert!(matches!(events.try_recv(), Ok(ControlEvent::CwdChanged(_))));

    // 两条查询都先处理、响应都留在队列里，模拟视图换格后才消费旧回报。
    assert!(super::handle_hover_cell(&mut terminal, &mut state, &control, 5, 0));
    assert!(super::handle_hover_cell(&mut terminal, &mut state, &control, 15, 0));

    let ControlEvent::HoveredLink(old) = events.try_recv().expect("旧格回报应在队列中") else {
      panic!("应是 HoveredLink");
    };
    assert_eq!(old.cell, (5, 0), "旧回报必须携带旧格坐标");
    assert!(
      matches!(&old.link, Some(zhimaterm_terminal::TerminalLink::FilePath { path, .. }) if path.as_ref() == "a.txt"),
      "旧格回报应是 a.txt：{old:?}"
    );

    let ControlEvent::HoveredLink(new) = events.try_recv().expect("新格回报应在队列中") else {
      panic!("应是 HoveredLink");
    };
    assert_eq!(new.cell, (15, 0));
    assert!(
      matches!(&new.link, Some(zhimaterm_terminal::TerminalLink::FilePath { path, .. }) if path.as_ref() == "b.txt"),
      "新格回报应是 b.txt：{new:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn revalidate_hovered_link_refreshes_the_same_cell_after_output_changes() {
    let dir = temp_dir("hover-revalidate-output");
    std::fs::write(dir.join("a.txt"), "x").expect("写 a.txt");
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 4, (8, 16)), 100);
    terminal.advance(b"see a.txt\r\n");
    let mut state = SessionState::default();
    let (control, events) = bounded(8);
    super::apply_link_directory(&mut terminal, true, Some(&dir));
    assert!(super::handle_hover_cell(&mut terminal, &mut state, &control, 5, 0));
    let ControlEvent::HoveredLink(report) = events.try_recv().expect("首次悬停应发一条") else {
      panic!("应是 HoveredLink");
    };
    assert_eq!(report.cell, (5, 0));

    assert!(
      !super::revalidate_hovered_link(&mut terminal, &mut state, &control),
      "内容不变不重发"
    );
    assert!(events.try_recv().is_err(), "内容不变不应有控制事件");

    terminal.advance(b"\x1b[1;1H\x1b[2K");
    assert!(super::revalidate_hovered_link(&mut terminal, &mut state, &control));
    let ControlEvent::HoveredLink(report) = events.try_recv().expect("清掉链接后应重发") else {
      panic!("应是 HoveredLink");
    };
    assert_eq!(report.cell, (5, 0), "重校验必须沿最后查询格，不能漂移");
    assert!(report.link.is_none(), "同格内容已不是链接");
    assert_eq!(state.hovered_link.as_ref(), Some(&report), "去重基准要跟随新结果");
    assert!(
      !super::revalidate_hovered_link(&mut terminal, &mut state, &control),
      "同一结果只发一次"
    );
    assert!(events.try_recv().is_err());
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// resize 重排后同一格可能被截断或换行：帧前重校验按原格坐标再解析，
  /// 旧链接不能残留在新画面上。
  #[test]
  fn revalidate_hovered_link_tracks_resize_reflow() {
    let dir = temp_dir("hover-revalidate-resize");
    std::fs::write(dir.join("a.txt"), "x").expect("写 a.txt");
    let mut terminal = new_terminal(BackendKind::Ghostty, (20, 4, (8, 16)), 100);
    terminal.advance(b"0123456789 see a.txt");
    let mut state = SessionState::default();
    let (control, events) = bounded(8);
    super::apply_link_directory(&mut terminal, true, Some(&dir));
    assert!(super::handle_hover_cell(&mut terminal, &mut state, &control, 15, 0));
    let _ = events.try_recv();

    terminal.resize(10, 4);
    assert!(super::revalidate_hovered_link(&mut terminal, &mut state, &control));
    let ControlEvent::HoveredLink(report) = events.try_recv().expect("重排后应重发") else {
      panic!("应是 HoveredLink");
    };
    assert_eq!(report.cell, (15, 0), "格坐标仍取最后查询值");
    assert!(report.link.is_none(), "窄列后 a.txt 已不在该格");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 滚动改变视口后，同一格可能露出别的行：wheel 命令置脏，帧前重校验
  /// 用原格坐标重新解析并发 None，不能把旧链接留在视口上。
  #[test]
  fn revalidate_hovered_link_tracks_the_scrolled_viewport() {
    let dir = temp_dir("hover-revalidate-scroll");
    std::fs::write(dir.join("a.txt"), "x").expect("写 a.txt");
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 4, (8, 16)), 100);
    terminal.advance(b"older one\r\nolder two\r\nline 0\r\nline 1\r\nline 2\r\nsee a.txt");
    let mut state = SessionState::default();
    let (control, events) = bounded(8);
    super::apply_link_directory(&mut terminal, true, Some(&dir));
    assert!(super::handle_hover_cell(&mut terminal, &mut state, &control, 5, 3));
    let _ = events.try_recv();

    let wheel = MouseGesture {
      action: MouseAction::Wheel(WheelDirection::Up, 1),
      column: 5,
      row: 3,
      side: CellSide::Left,
      modifiers: GestureModifiers::default(),
    };
    assert!(super::apply_local_mouse(&wheel, &mut terminal, &mut state));
    assert_eq!(terminal.display_offset(), 1, "视口上滚一行");
    assert!(super::revalidate_hovered_link(&mut terminal, &mut state, &control));
    let ControlEvent::HoveredLink(report) = events.try_recv().expect("滚动后应重发") else {
      panic!("应是 HoveredLink");
    };
    assert_eq!(report.cell, (5, 3));
    assert!(report.link.is_none(), "同格已露出无链接的行");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// 目录换走后，同一格必须按新目录重解析：handle_cwd_request 返回脏信号，
  /// 帧前重校验据此发新的 None 回报；格坐标保持原值。
  #[test]
  fn revalidate_hovered_link_uses_the_latest_link_directory() {
    let dir = temp_dir("hover-revalidate-cwd");
    let empty = temp_dir("hover-revalidate-cwd-empty");
    std::fs::write(dir.join("a.txt"), "x").expect("写 a.txt");
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 4, (8, 16)), 100);
    terminal.advance(b"see a.txt");
    let mut state = SessionState::default();
    let (control, events) = bounded(8);
    super::apply_link_directory(&mut terminal, true, Some(&dir));
    assert!(super::handle_hover_cell(&mut terminal, &mut state, &control, 5, 0));
    let _ = events.try_recv();

    let mut scrollback = Some(super::ScrollbackState::new(
      None,
      None,
      ScrollbackKind::Snapshot,
      None,
      100,
    ));
    assert!(
      super::handle_cwd_request(empty.clone(), true, &mut scrollback, &mut terminal, &control),
      "本地目录发布要返回脏信号，供帧前重校验触发"
    );
    assert!(matches!(events.try_recv(), Ok(ControlEvent::CwdChanged(_))));
    assert!(super::revalidate_hovered_link(&mut terminal, &mut state, &control));
    let ControlEvent::HoveredLink(report) = events.try_recv().expect("目录变化后应重发") else {
      panic!("应是 HoveredLink");
    };
    assert_eq!(report.cell, (5, 0));
    assert!(report.link.is_none(), "新目录没有 a.txt");
    assert_eq!(state.hovered_link.as_ref(), Some(&report));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&empty);
  }

  /// DragSelection 带 overshoot 的边缘自动滚动（CORE-12 的 worker 半边）：
  /// 越上缘的拖动让视口向上滚、选区延伸进滚入的历史行；每条命令至多
  /// 一档，持续拖动由连续事件驱动。
  #[test]
  fn drag_selection_with_overshoot_autoscrolls_at_the_edge() {
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 3, (8, 16)), 100);
    for index in 0..10 {
      terminal.advance(format!("line {index}\r\n").as_bytes());
    }
    let mut state = SessionState::default();
    // 在视口首行按下（本地选区路径）
    let press = MouseGesture {
      action: MouseAction::Press {
        button: MouseButton::Left,
        click_count: 1,
      },
      column: 5,
      row: 0,
      side: CellSide::Left,
      modifiers: GestureModifiers::default(),
    };
    assert!(super::apply_local_mouse(&press, &mut terminal, &mut state));
    let offset_before = terminal.display_offset();

    // 拖到视口上缘之外：视口向上滚，选区跟着延伸
    let mut dirty = false;
    for _ in 0..3 {
      let (report, step_dirty) = super::drag_selection_action(
        &mut terminal,
        &state,
        5,
        0,
        CellSide::Left,
        Some(zhimaterm_terminal::VerticalOvershoot::Up(10.0)),
      );
      assert!(report.is_none(), "程序没接管鼠标，不该有上报字节");
      dirty |= step_dirty;
    }
    assert!(dirty, "拖选要置脏");
    assert!(terminal.display_offset() > offset_before, "越上缘的拖动应向上自动滚动");
    assert!(!terminal.selection_is_empty(), "选区延伸进滚入的历史行");
  }

  /// S1 回归：程序接管鼠标（上报模式）时的 DragSelection 等价于左键按住
  /// 的移动——按 Mouse(Motion) 同一条上报路径出字节，视口不动、不做本地
  /// 选区延伸。Shift 旁路的本地拖选（选区手势进行中）仍走本地延伸。
  #[test]
  fn drag_selection_while_the_program_reports_mouse_goes_to_the_program() {
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 3, (8, 16)), 100);
    for index in 0..10 {
      terminal.advance(format!("line {index}\r\n").as_bytes());
    }
    terminal.advance(b"\x1b[?1000h\x1b[?1002h\x1b[?1006h");
    assert!(terminal.wants_mouse(), "前置：程序接管鼠标");
    let mut state = SessionState::default();
    let offset_before = terminal.display_offset();

    // 真实时序里按下已上报给程序（核心记住了按住状态，motion 才有上报）；
    // 视图此时不会发本地选区命令，所以 worker 侧没有选区手势
    let press = MouseGesture {
      action: MouseAction::Press {
        button: MouseButton::Left,
        click_count: 1,
      },
      column: 5,
      row: 2,
      side: CellSide::Left,
      modifiers: GestureModifiers::default(),
    };
    assert!(matches!(
      terminal.dispatch_mouse(&press),
      zhimaterm_terminal::MouseDispatch::Program(_)
    ));

    // 拖出上缘：上报给程序（SGR 1006 的按下拖动 motion，格坐标钳制后
    // 1 起计），视口不动
    let (report, dirty) = super::drag_selection_action(
      &mut terminal,
      &state,
      5,
      0,
      CellSide::Left,
      Some(zhimaterm_terminal::VerticalOvershoot::Up(10.0)),
    );
    assert!(report.is_some(), "程序接管时应有鼠标上报字节");
    assert!(report.unwrap().starts_with(b"\x1b[<"), "应走 SGR 鼠标上报编码");
    assert!(!dirty, "上报路径不置脏（与 Mouse(Motion) 同口径）");
    assert_eq!(terminal.display_offset(), offset_before, "视口偏移不变");
    assert!(terminal.selection_is_empty(), "不做本地选区延伸");

    // Shift 旁路的本地拖选进行中：仍走本地延伸 + 边缘滚动
    let bypass_press = MouseGesture {
      action: MouseAction::Press {
        button: MouseButton::Left,
        click_count: 1,
      },
      column: 5,
      row: 0,
      side: CellSide::Left,
      modifiers: GestureModifiers {
        shift: true,
        ..GestureModifiers::default()
      },
    };
    match terminal.dispatch_mouse(&bypass_press) {
      zhimaterm_terminal::MouseDispatch::Local => {
        assert!(super::apply_local_mouse(&bypass_press, &mut terminal, &mut state));
      }
      other => panic!("Shift 旁路应归本地手势：{other:?}"),
    }
    let (report, dirty) = super::drag_selection_action(
      &mut terminal,
      &state,
      5,
      0,
      CellSide::Left,
      Some(zhimaterm_terminal::VerticalOvershoot::Up(10.0)),
    );
    assert!(report.is_none(), "本地拖选不上报");
    assert!(dirty, "本地延伸要置脏");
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

  /// 空闲写盘到期所需的 ScrollbackState 预热：有输出 + 上次输出已过空闲期。
  fn primed_for_persist(state: &mut ScrollbackState) {
    state.note_output();
    state.last_output = Instant::now()
      .checked_sub(SCROLLBACK_IDLE + Duration::from_millis(1))
      .unwrap();
  }

  /// RS-02：备用屏期间照常保存（核心快照含两块屏）；对照 JSONL 路径在
  /// 备用屏跳过（RS-18 行为不变）。
  #[test]
  fn snapshot_is_written_on_the_alternate_screen() {
    let dir = temp_dir("snap-alt");
    let snapshot = dir.join("1.snapshot");
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 8, (8, 16)), 100);
    for index in 0..30 {
      terminal.advance(format!("history {index}\n").as_bytes());
    }
    terminal.advance(b"\x1b[?1049h");
    assert!(terminal.is_alt_screen(), "前置：前台是全屏程序");
    let (control, _events) = bounded(8);

    let mut state = ScrollbackState::new(Some(snapshot.clone()), None, ScrollbackKind::Snapshot, None, 100);
    primed_for_persist(&mut state);
    let _ = state.tick(&mut terminal, &control, true);
    assert!(snapshot.exists(), "备用屏期间快照照常写出");

    // 对照（RS-18）：JSONL 路径在备用屏不写
    let log = dir.join("1.log");
    let mut transcript = ScrollbackState::new(Some(log.clone()), None, ScrollbackKind::Transcript, None, 100);
    primed_for_persist(&mut transcript);
    let _ = transcript.tick(&mut terminal, &control, true);
    assert!(!log.exists(), "JSONL 在备用屏不写：{} 前的历史被备用屏挡住", "主屏");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// RS-16：运行中关闭设置删掉本格快照、它的 .tmp，连同另一后端的旧文件
  /// （RS-17 的关闭清理）。关闭态不排写盘唤醒。
  #[test]
  fn disabling_restore_removes_the_snapshot_file() {
    let dir = temp_dir("snap-disable");
    let snapshot = dir.join("1.snapshot");
    let log = dir.join("1.log");
    std::fs::write(&snapshot, b"payload").unwrap();
    std::fs::write(dir.join("1.snapshot.tmp"), b"orphan").unwrap();
    std::fs::write(&log, b"stale").unwrap();
    let mut state = ScrollbackState::new(
      Some(snapshot.clone()),
      Some(log.clone()),
      ScrollbackKind::Snapshot,
      None,
      100,
    );
    state.set_path(None);
    assert!(!snapshot.exists(), "关闭即删本格快照");
    assert!(!dir.join("1.snapshot.tmp").exists(), "写了一半的孤儿一起清");
    assert!(!log.exists(), "另一后端的旧文件随关闭记录清掉");
    assert!(state.next_wakeup(true).is_none(), "关闭态不排写盘定时器");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// RS-17：落点按后端分派——恢复只认本后端的文件；新文件落定后旧文件
  /// 清掉（同编号 .log 与 .snapshot 互斥）。
  #[test]
  fn scrollback_files_of_the_other_backend_are_not_restored() {
    let configured = std::path::PathBuf::from("7.log");
    let ghostty = scrollback_paths_for(configured.clone(), BackendKind::Ghostty);
    assert_eq!(ghostty.write, std::path::PathBuf::from("7.snapshot"));
    assert_eq!(ghostty.stale.as_deref(), Some(configured.as_path()));
    let alacritty = scrollback_paths_for(configured.clone(), BackendKind::Alacritty);
    assert_eq!(alacritty.write, configured);
    assert_eq!(alacritty.stale.as_deref(), Some(std::path::Path::new("7.snapshot")));

    // 写侧互斥：新快照落定后同编号旧 .log 清掉
    let dir = temp_dir("snap-mutex");
    let snapshot = dir.join("1.snapshot");
    let log = dir.join("1.log");
    std::fs::write(&log, b"old alacritty log").unwrap();
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 8, (8, 16)), 100);
    terminal.advance(b"content\n");
    let (control, _events) = bounded(8);
    let mut state = ScrollbackState::new(
      Some(snapshot.clone()),
      Some(log.clone()),
      ScrollbackKind::Snapshot,
      None,
      100,
    );
    primed_for_persist(&mut state);
    let _ = state.tick(&mut terminal, &control, true);
    assert!(snapshot.exists(), "新快照落盘");
    assert!(!log.exists(), "同编号 .log 与 .snapshot 互斥");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// RS-14：快照门等待可信尺寸——等待期间不写盘；首个 Resize 按可信几何
  /// 换入重建的模型；坏快照按「没有可恢复内容」处理且不吞掉现有模型。
  #[test]
  fn snapshot_restore_waits_for_a_trusted_size() {
    let options = SessionOptions {
      scheme: Some(Arc::new(zhimaterm_base::theme::default_theme().scheme)),
      ..SessionOptions::default()
    };
    let geometry = zhimaterm_terminal::RestoreGeometry {
      columns: 40,
      lines: 8,
      cell_width: 8,
      cell_height: 16,
      history: 100,
    };

    // 等待期间：门开着（不写盘），模型保持空屏
    let mut source = new_terminal(BackendKind::Ghostty, (40, 8, (8, 16)), 100);
    source.advance(b"history-probe\r\n");
    let bytes = source.export_snapshot().expect("导出快照");
    let mut hold = Some(RestoreHold::SnapshotPending {
      bytes,
      divider: "—— d ——".into(),
    });
    assert!(!restore_poured(&hold), "快照未换入前不写盘");

    // 坏快照：模型不被换、门关闭（此后允许写盘覆盖坏文件）
    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 8, (8, 16)), 100);
    let mut broken = Some(RestoreHold::SnapshotPending {
      bytes: b"junk".to_vec(),
      divider: "—— d ——".into(),
    });
    pour_snapshot_hold(&mut broken, &mut terminal, geometry, &options);
    assert!(broken.is_none(), "失败按没有可恢复内容处理，门关闭");
    assert_eq!(terminal.snapshot().history_size, 0, "坏快照不换入模型");

    // 首个 Resize（可信几何）：重建的模型带着快照历史
    pour_snapshot_hold(&mut hold, &mut terminal, geometry, &options);
    assert!(hold.is_none(), "换入后门关闭");
    assert!(terminal.snapshot().history_size > 0, "恢复内容进历史");
    assert!(restore_poured(&hold), "换入后回滚文件可写");
  }

  /// RS-14：换入的模型是全新核心（明暗、图像介质、链接目录都是核心上的
  /// 状态）——此前经 [`SessionOptions`] 生效的选项随换入重装，不随被换掉
  /// 的旧模型丢失。三项各取一个可观察面：应答、入库、悬停成链。⌥ 语义
  /// 不在此列：核心把 option-as-alt 的分支编译期门控在 Darwin，其余平台
  /// 没有可观察面。
  #[test]
  fn snapshot_swap_keeps_session_options() {
    use base64::Engine;
    use zhimaterm_terminal::TerminalLink;

    let directory = temp_dir("rs14-options");
    std::fs::create_dir_all(directory.join("src")).expect("建链接目录");
    std::fs::write(directory.join("src").join("main.rs"), b"").expect("建被识别的文件");
    let image_path = directory.join("pixel.img");
    std::fs::write(&image_path, [0xFF, 0x00, 0x00, 0xFF]).expect("写图像文件");
    // 浅色主题才能区分「装过」与「没装」：全新核心按深色应答
    let light = zhimaterm_base::theme::builtin("GitHub Light")
      .expect("内置浅色主题")
      .scheme;
    let options = SessionOptions {
      scheme: Some(Arc::new(light)),
      link_directory: (true, Some(directory.clone())),
      ..SessionOptions::default()
    };
    let geometry = zhimaterm_terminal::RestoreGeometry {
      columns: 40,
      lines: 8,
      cell_width: 8,
      cell_height: 16,
      history: 100,
    };
    let mut source = new_terminal(BackendKind::Ghostty, (40, 8, (8, 16)), 100);
    source.advance(b"history-probe\r\nsrc/main.rs:12 end");
    let bytes = source.export_snapshot().expect("导出快照");

    let mut terminal = new_terminal(BackendKind::Ghostty, (40, 8, (8, 16)), 100);
    let mut hold = Some(RestoreHold::SnapshotPending {
      bytes,
      divider: "—— d ——".into(),
    });
    pour_snapshot_hold(&mut hold, &mut terminal, geometry, &options);
    assert!(hold.is_none(), "换入后门关闭");

    // 浅色主题：明暗查询答 997;2（全新核心按深色应答，不重装会答 997;1）
    terminal.advance(b"\x1b[?996n");
    assert!(
      terminal
        .take_requests()
        .iter()
        .any(|request| matches!(request, TermRequest::PtyWrite(text) if text.contains("997;2"))),
      "主题明暗随换入重装"
    );

    // 本地介质：file 上传入库，而不是核心拒答 EINVAL
    terminal.advance(
      format!(
        "\x1b_Ga=T,t=f,f=32,s=1,v=1,c=1,r=1,i=1,q=1;{}\x1b\x07",
        base64::engine::general_purpose::STANDARD.encode(image_path.as_os_str().as_encoded_bytes())
      )
      .as_bytes(),
    );
    assert_eq!(terminal.snapshot().images.len(), 1, "图像介质随换入重装");

    // 链接目录：快照屏推进历史后是第 1 行，相对路径按目录解析成链
    terminal.scroll(100_000);
    assert!(
      matches!(
        terminal.link_at(12, 1),
        Some(TerminalLink::FilePath { path, line: Some(12), .. }) if path.as_ref() == "src/main.rs"
      ),
      "链接目录随换入重装：{:?}",
      terminal.link_at(12, 1)
    );
    std::fs::remove_dir_all(&directory).expect("清理临时目录");
  }

  /// RS-19：空闲压缩的分批调度——未到触发期不跑批；空闲满触发期跑第一批；
  /// 还有后续就按批间隔排程；报完之后核心又有进展（活动代数变化）重新
  /// 武装；新输出让路；之后有输出重新武装。
  #[test]
  fn history_is_compressed_in_bounded_batches_when_idle() {
    // 先构造再取基准：武装时刻必须不晚于 base，断言才是确定性的
    let mut scheduler = CompressionScheduler::new(true);
    let base = Instant::now();

    // 未到触发期：不跑批
    assert!(!scheduler.due(base + Duration::from_secs(2), 0), "空闲未满不触发");
    assert!(!scheduler.due(base, 0), "构造时刻即武装，触发期从现在起算");

    // 空闲满触发期：跑第一批，报账后进入分批态
    assert!(scheduler.due(base + COMPRESS_IDLE_TRIGGER, 0), "空闲满即触发");
    scheduler.step_done(CompressionStep::Pending, 7);
    assert_eq!(
      scheduler.next_wakeup(base + COMPRESS_IDLE_TRIGGER),
      Some(COMPRESS_BATCH_INTERVAL),
      "还有后续批按批间隔排程"
    );
    assert!(scheduler.due(base + COMPRESS_IDLE_TRIGGER + COMPRESS_BATCH_INTERVAL, 7));

    // 新输出让路：批次停下，重新等完整空闲期
    let after_output = base + COMPRESS_IDLE_TRIGGER + COMPRESS_BATCH_INTERVAL;
    scheduler.note_output(after_output);
    assert!(
      !scheduler.due(after_output + Duration::from_millis(100), 7),
      "新输出让压缩让路"
    );
    assert_eq!(
      scheduler.next_wakeup(after_output),
      Some(COMPRESS_IDLE_TRIGGER),
      "重新等完整触发期"
    );

    // 报完：回到空闲等待（不再排任何压缩唤醒）
    assert!(scheduler.due(after_output + COMPRESS_IDLE_TRIGGER, 7));
    scheduler.step_done(CompressionStep::Complete, 9);
    assert_eq!(scheduler.next_wakeup(after_output + COMPRESS_IDLE_TRIGGER), None);
    assert!(!scheduler.due(after_output + COMPRESS_IDLE_TRIGGER, 9), "报完不再触发");

    // 报完之后核心又有进展（活动代数变化）：重新武装，不是继续沉默
    let progressed = after_output + COMPRESS_IDLE_TRIGGER + Duration::from_secs(1);
    assert!(!scheduler.due(progressed, 10), "代数刚变：从这一刻起重新等触发期");
    assert_eq!(
      scheduler.next_wakeup(progressed),
      Some(COMPRESS_IDLE_TRIGGER),
      "代数变化重新武装"
    );
    assert!(scheduler.due(progressed + COMPRESS_IDLE_TRIGGER, 10), "再满触发期就跑");

    // 之后的新输出同样重新武装
    scheduler.step_done(CompressionStep::Complete, 10);
    let later = progressed + COMPRESS_IDLE_TRIGGER + Duration::from_secs(1);
    scheduler.note_output(later);
    assert!(scheduler.next_wakeup(later).is_some(), "新输出重新武装触发");
  }

  /// RS-19：核心不支持压缩时整个调度器沉默——任何时刻都不跑批、不排唤醒。
  /// 两种来路：后端一开始就不提供（alacritty），或 ghostty 在首次触发时
  /// 报 Unsupported（平台不支持）——后者必须永久停排，不能每次输出后
  /// 空闲满 5 秒又去探一次。
  #[test]
  fn compression_is_not_scheduled_for_unsupported_cores() {
    let mut scheduler = CompressionScheduler::new(false);
    let later = Instant::now() + Duration::from_secs(60);
    assert!(!scheduler.due(later, 0));
    assert_eq!(scheduler.next_wakeup(later), None, "不支持就不排唤醒");
    scheduler.note_output(later);
    assert_eq!(
      scheduler.next_wakeup(later + Duration::from_secs(10)),
      None,
      "不支持时新输出也不排唤醒"
    );
    assert!(!scheduler.due(later + Duration::from_secs(10), 0));

    // ghostty 在首次触发时探明平台不支持
    let mut scheduler = CompressionScheduler::new(true);
    let base = Instant::now();
    assert!(scheduler.due(base + COMPRESS_IDLE_TRIGGER, 0), "首次照常触发");
    scheduler.step_done(CompressionStep::Unsupported, 0);
    assert_eq!(
      scheduler.next_wakeup(base + COMPRESS_IDLE_TRIGGER),
      None,
      "Unsupported 后不排唤醒"
    );
    scheduler.note_output(base + COMPRESS_IDLE_TRIGGER + Duration::from_secs(1));
    let much_later = base + COMPRESS_IDLE_TRIGGER + Duration::from_secs(600);
    assert!(!scheduler.due(much_later, 0), "之后的新输出不再唤醒压缩");
    assert_eq!(scheduler.next_wakeup(much_later), None);
  }

  /// GX-04（worker 半边）：动画按核心报的帧间隔排唤醒，到点那次 tick 是
  /// 帧边界（置脏出新帧）；核心报 None 即停止排程；之后恢复播放再排。
  #[test]
  fn animation_scheduler_wakes_at_frame_delays_and_stops() {
    let mut scheduler = AnimationScheduler::default();
    // 脚本化的核心应答：首次见到动画 → 下一帧 100；帧间查询 → 仍是 200；
    // 200ms 的 tick 推进末帧并报 None（停止）；之后恢复播放报 300
    let mut replies =
      std::collections::VecDeque::from(vec![Some(100u64), Some(200u64), Some(200u64), None, Some(700u64)]);
    let mut tick = |_: u64| replies.pop_front().flatten();

    // 首次见到动画：不置脏（上传帧已随输出置脏），按帧间隔排程
    let (advanced, wait) = scheduler.tick(0, false, &mut tick);
    assert!(!advanced);
    assert_eq!(wait, Some(Duration::from_millis(100)));

    // 到点：帧边界置脏，核心给下一帧时刻
    let (advanced, wait) = scheduler.tick(100, false, &mut tick);
    assert!(advanced, "到点的 tick 就是帧推进");
    assert_eq!(wait, Some(Duration::from_millis(100)));

    // 帧间其他唤醒：不置脏，等剩余时间
    let (advanced, wait) = scheduler.tick(150, false, &mut tick);
    assert!(!advanced);
    assert_eq!(wait, Some(Duration::from_millis(50)));

    // 最后一次到点：核心报 None——末帧推进后停止排程（GX-04 停止动画）
    let (advanced, wait) = scheduler.tick(200, false, &mut tick);
    assert!(advanced);
    assert_eq!(wait, None, "核心报 None 不再排唤醒");
    let (advanced, wait) = scheduler.tick(400, false, &mut tick);
    assert!(!advanced);
    assert_eq!(wait, Some(Duration::from_millis(300)), "恢复播放后重新排程");
  }

  /// GX-05（worker 半边）：备用屏期间不排任何动画唤醒；出备用屏后由
  /// 下一轮重新排程。会话结束的停止由主循环退出保证（调度随 worker 终止）。
  #[test]
  fn animation_scheduler_pauses_on_the_alt_screen() {
    let mut scheduler = AnimationScheduler::default();
    let mut replies = std::collections::VecDeque::from(vec![Some(100u64), Some(200u64)]);
    let mut tick = |_: u64| replies.pop_front().flatten();

    let (_, wait) = scheduler.tick(0, false, &mut tick);
    assert_eq!(wait, Some(Duration::from_millis(100)));

    // 进备用屏：唤醒撤下（ GX-05 的图像删除/备用屏分支）
    let (advanced, wait) = scheduler.tick(50, true, &mut tick);
    assert!(!advanced);
    assert_eq!(wait, None, "备用屏期间不排动画唤醒");

    // 出备用屏：核心仍报下一帧就恢复排程
    let (advanced, wait) = scheduler.tick(60, false, &mut tick);
    assert!(!advanced);
    assert_eq!(wait, Some(Duration::from_millis(140)));
  }

  /// 两个空闲唤醒源的自旋防线（ADR-049 修订段记录过 0 延时自旋事故）：
  /// 主循环待命段（worker.rs 的 `tick_after` 取 min）按本测的调用序消费
  /// 两个调度器——到点的那轮允许一次 0 延时唤醒（立即跑批），但随后必须
  /// 换成非零间隔或沉默；任何状态下都不允许连续两轮 0 延时。
  #[test]
  fn idle_wakeups_take_a_zero_delay_only_once_then_settle() {
    // 压缩：到点轮的等待是 0（立即跑批）→ 分批态按批间隔排程（非零）→
    // 报完沉默（None）。0 → 非零 → None，不出现 0 → 0。
    let mut compression = CompressionScheduler::new(true);
    let base = Instant::now();
    let due_at = base + COMPRESS_IDLE_TRIGGER;
    let mut waits = vec![compression.next_wakeup(due_at)];
    if waits[0] == Some(Duration::ZERO) {
      compression.step_done(CompressionStep::Pending, 0);
      waits.push(compression.next_wakeup(due_at));
    }
    let last = *waits.last().expect("至少一轮等待");
    if last.is_some() {
      compression.step_done(CompressionStep::Complete, 0);
      waits.push(compression.next_wakeup(due_at));
    }
    assert_eq!(
      waits,
      vec![Some(Duration::ZERO), Some(COMPRESS_BATCH_INTERVAL), None],
      "到点跑一批后按批间隔排程，报完沉默：{waits:?}"
    );

    // 动画：到点 tick 后核心给下一帧时刻（未来）→ 等待非零；核心报 None
    // → 沉默。核心回过去的时刻才可能出现 0 延时，那是一帧之内的即时推进，
    // 下一轮核心必须给出未来时刻（核心契约），调度器不无限跟 0。
    let mut animation = AnimationScheduler::default();
    let mut replies = std::collections::VecDeque::from(vec![Some(100u64), Some(200u64), None]);
    let mut tick = |_: u64| replies.pop_front().flatten();
    let (_, first) = animation.tick(0, false, &mut tick);
    assert_eq!(first, Some(Duration::from_millis(100)));
    let (advanced, second) = animation.tick(100, false, &mut tick);
    assert!(advanced);
    assert_eq!(second, Some(Duration::from_millis(100)), "帧间隔非零");
    let (_, third) = animation.tick(200, false, &mut tick);
    assert_eq!(third, None, "核心报 None 即沉默");
  }
}
