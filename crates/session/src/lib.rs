//! 会话域：命令/事件协议、会话内核与传输层。本地 Shell（含 WSL）经
//! `transport::local` 的 PTY 传输接入同一套 worker 协议。
//!
//! 终端状态（网格、选区、滚动位置、终端模式）只归 worker 独占；UI 侧拿到的
//! 只有命令句柄、控制事件和可替换的画面帧，因此并发边界由协议确定，而非靠约定。
//!
//! 依赖方向（ADR-007 修订十七，Cargo 依赖图强制）：本 crate 依赖
//! `zhimaterm-terminal`、`zhimaterm-local` 与 `zhimaterm-base`，不引用
//! 根包（外壳/视图）。SSH/SFTP 已移除（ADR-079）。

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::Result;
use smol::channel::{Receiver, Sender, TrySendError};

use zhimaterm_base::input::{CellSide, KeyInput, MouseGesture};

use zhimaterm_terminal::{SearchDirection, SearchOutcome, TerminalSnapshot};

pub mod agent;
pub mod agent_hook;
pub mod agent_hook_install;
mod osc;
mod osc7;
mod program_resume;
mod record_file;
mod scrollback;
mod transport;
mod worker;

#[cfg(test)]
mod tests;

/// Agent 会话恢复记录（ADR-069）：按本地格编号落盘，重启后由用户确认恢复。
pub use agent::{AGENT_SESSION_VERSION, AgentRecordIdentity, AgentSessionRecord};
/// 回滚文件的命名契约（构造与解析两侧，`scrollback` 单点）。
pub use scrollback::{file_for, session_number_of, snapshot_file_for};

/// 注入本地 PTY 的 TERM 值。
pub const DEFAULT_TERM: &str = "xterm-256color";

/// 宿主本地 Shell 的来源标签。WSL 的描述带发行版名；关闭确认据此决定
/// 来源行是否还有信息量。
pub const LOCAL_SOURCE_LABEL: &str = "本地Shell";

/// 会话要连到哪里。SSH 已移除（ADR-079），只剩本地 Shell（含 WSL）。
#[derive(Clone, Debug)]
pub enum SessionTarget {
  /// 本地 Shell：默认登录 Shell，或某个 WSL 发行版（ADR-021，两者共用
  /// 本地 PTY 传输，只是子进程命令不同）
  Local { shell: LocalShell },
}

/// 本地会话的子进程目标（ADR-021）。`Wsl` 变体与 `Modal::Wsl` 同款收敛：变体本身
/// `#[cfg(windows)]`，全部构造点与匹配臂同门控——「WSL 只在 Windows 存在」是编译期
/// 事实，两侧穷尽性各自自然成立，不引入运行时兜底分支。
#[derive(Clone, Debug)]
pub enum LocalShell {
  /// 平台默认登录 Shell（Windows 是 pwsh/powershell，其余是 login shell）。
  /// `cwd` = 设置里的默认工作目录；None 落在 home。
  Default { cwd: Option<std::path::PathBuf> },
  /// WSL 发行版：经 ConPTY 启动 System32 的 wsl.exe
  #[cfg(windows)]
  Wsl { distro: String },
  /// 设置指定的 Shell（绝对路径，登录 Shell 语义）与工作目录（ADR-036）。
  /// 路径可用性在设置表单校验；这里只管按用户选择的语义启动。
  Program {
    program: std::path::PathBuf,
    cwd: Option<std::path::PathBuf>,
  },
}

impl LocalShell {
  /// WSL 格的进程树在 Linux 子系统里，宿主侧探针枚举不到（ADR-028）。
  /// 非 Windows 平台没有 WSL 变体，恒为 false。
  pub fn is_wsl(&self) -> bool {
    #[cfg(windows)]
    {
      matches!(self, Self::Wsl { .. })
    }
    #[cfg(not(windows))]
    {
      false
    }
  }

  /// 启动目录：Default/Program 的 `cwd`；WSL 的目录在子系统里、宿主侧
  /// 没有，恒为 None。
  pub fn cwd(&self) -> Option<&std::path::Path> {
    match self {
      Self::Default { cwd } | Self::Program { cwd, .. } => cwd.as_deref(),
      #[cfg(windows)]
      Self::Wsl { .. } => None,
    }
  }

  /// 换启动目录（ADR-054 的新会话继承）：Default/Program 生效；WSL 没有
  /// 宿主侧目录，原样返回。
  pub fn with_cwd(self, cwd: Option<std::path::PathBuf>) -> Self {
    match self {
      Self::Default { .. } => Self::Default { cwd },
      Self::Program { program, .. } => Self::Program { program, cwd },
      #[cfg(windows)]
      wsl @ Self::Wsl { .. } => wsl,
    }
  }
}

impl SessionTarget {
  /// 会话栏与标题栏里显示的来源：本地会话显示 本地Shell（WSL 格显示发行版名）。
  pub fn description(&self) -> String {
    match self {
      Self::Local { shell } => match shell {
        LocalShell::Default { .. } | LocalShell::Program { .. } => LOCAL_SOURCE_LABEL.into(),
        #[cfg(windows)]
        LocalShell::Wsl { distro } => format!("WSL · {distro}"),
      },
    }
  }
}

/// 会话初始尺寸的来源。PTY 的行列是子进程的出生属性（openpty 的 winsize），
/// 回滚恢复也要在最终宽度上折行，所以 worker 必须在尺寸
/// 就绪后才开工（ADR-046）。两种变体对应「谁拥有尺寸」：UI 起的格在首帧
/// layout 前不知道真实行列，交给 worker 等待；测试与探针直接给定权威行列。
pub enum StartupSize {
  /// 等待 UI 上报的真实行列（上限见 worker 的 `STARTUP_SIZE_WAIT`），
  /// 超时用 `fallback` 兜底——只在 layout 迟迟没有发生时才走到。
  AwaitLayout { fallback: (usize, usize) },
  /// 直接给定：open、模型与回滚恢复都在它上面发生，不经等待。目前只有
  /// cfg(test) 的调用方（tests/support 与 session_e2e）构造它，生产路径
  /// 全部 AwaitLayout；测试构建保留 dead_code 检查，构造方消失会重新报出。
  #[cfg_attr(not(test), allow(dead_code))]
  Fixed(usize, usize),
}

/// 会话启动参数。
pub struct SessionConfig {
  /// 初始行列的来源与兜底值。
  pub size: StartupSize,
  pub target: SessionTarget,
  /// 本地格的会话编号（ADR-069）：Agent 恢复记录按它命名，并经环境变量
  /// `ZHIMATERM_PANE_ID` 暴露给本 PTY 的子进程。
  pub number: usize,
  /// 终端核心后端（ADR-050）：构造终端模型时选定，会话存活期内不变。
  pub backend: zhimaterm_terminal::backend::BackendKind,
  /// 滚动历史上限（ADR-035）：构造终端模型的初始值；运行中调整走
  /// `Session::set_params`。
  pub history: usize,
  /// 本地格的回滚持久化文件（ADR-039）：worker 启动时读回、空闲时写回。
  pub scrollback: Option<std::path::PathBuf>,
  /// Agent 会话恢复记录文件（ADR-069）：None = 不记录（设置关闭、WSL）。
  /// worker 收到合法的 7577 报告后立即写私有文件；用户显式丢弃时删除。
  pub agent_record: Option<std::path::PathBuf>,
  /// PowerShell cwd 集成（ADR-070）：开启时本地 PowerShell 会话注入 OSC 7
  /// prompt 包装，worker 用 OSC 7 代替 PEB 采样。仅新会话读取该设置。
  pub cwd_integration: bool,
}

/// 命令队列上限：界面卡顿时不允许按键在内存里无限堆积。
const COMMAND_QUEUE_CAPACITY: usize = 256;
/// 关闭唤醒只保留一个信号：重复关闭共享同一次排队的唤醒。
const SHUTDOWN_QUEUE_CAPACITY: usize = 1;
/// 画面帧只保留一帧：UI 没取走时 worker 用阻塞背压等它，而不是继续堆积或丢弃最后一帧。
const FRAME_QUEUE_CAPACITY: usize = 1;
/// 控制事件（启动/退出/复制结果）必须送达，容量按低频事件给足。
const CONTROL_QUEUE_CAPACITY: usize = 8;
/// 收尾在后台线程执行：回收子进程、join 读线程这些有界等待都给系统短暂卡顿
/// 留足余量，但每一步必须有上限，极端情况放弃该步继续收尾。
const SHUTDOWN_STEP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Session {
  inner: Arc<HandleInner>,
}

struct HandleInner {
  commands: Sender<SessionCommand>,
  shutdown: Sender<()>,
}

impl Drop for HandleInner {
  fn drop(&mut self) {
    let _ = self.shutdown.try_send(());
  }
}

/// 运行中可变的终端参数：构造期与运行期共用一份值类型，运行中调整经
/// [`Session::set_params`] 推给 worker。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeParams {
  /// macOS 上 ⌥ 键的语义（ADR-033）：⌥ 当 Alt 时按键改报基础键码 + alt 修饰。
  pub option_as_alt: bool,
  /// 滚动历史上限（ADR-035）：调小会截掉超出部分的历史，语义如实。
  pub scrolling_history: usize,
}

/// UI -> worker。全部可克隆、可跨线程传递，不携带任何终端状态。
enum SessionCommand {
  /// 语义按键：字节编码需要终端模式，因此由 worker 完成
  Key(KeyInput),
  /// 窗口焦点进入/离开：只在程序打开了 FOCUS_IN_OUT 时才有字节
  Focus(bool),
  Paste(String),
  /// IME 提交的文本：按原样写入 PTY，不是粘贴，不做 bracketed paste 包裹
  Input(String),
  /// 鼠标手势：上报给程序还是变成本地选区/滚动，由 worker 按终端模式决定
  Mouse(MouseGesture),
  CopySelection,
  Resize {
    columns: usize,
    lines: usize,
    /// 单元格像素尺寸：CSI 14t 应答与 PTY 的像素尺寸都要用
    cell_width: u16,
    cell_height: u16,
  },
  /// 终端内搜索（ADR-015）：模式串、正则开关与方向（回车向前 / ⇧回车向后）。
  /// 每次编辑增量发一次；命中与高亮都由 worker 侧的终端模型给出。
  Search {
    pattern: String,
    regex: bool,
    direction: SearchDirection,
  },
  /// 关闭搜索条：清掉 worker 侧的当前匹配与高亮。
  ClearSearch,
  /// 切换配色方案：网格存语义色，换引用下一帧生效。
  SetTheme(std::sync::Arc<zhimaterm_base::theme::ColorScheme>),
  /// 运行中调整终端参数：一个值类型一条命令，新增参数只扩展载荷。
  SetParams(RuntimeParams),
  /// 运行中开关回滚持久化（设置「关闭后恢复会话内容」，ADR-039）：
  /// None = 停止写盘并删掉本格文件；Some = 从这个路径恢复写盘。
  /// 恢复（读回）只在会话启动时发生，运行中打开不会再灌旧内容。
  SetScrollback(Option<std::path::PathBuf>),
  /// 用户确认恢复 Agent 会话（ADR-069）：worker 只接受记录折算出的模板
  /// 命令，不直接拼原始字符串。
  ResumeAgent(AgentSessionRecord),
  /// 丢弃本格的 Agent 恢复记录（用户点「忽略」）。带 expected identity：
  /// 迟到的报告已经换成新会话时，旧提示不能把新记录删掉。
  DiscardAgent(AgentRecordIdentity),
  /// 运行中开关 Agent 记录（ADR-069）：None = 停止并删除本格记录。
  SetAgentRecord(Option<std::path::PathBuf>),
  /// 命令标记导航（ADR-078 CORE-24 / UX-39–43）：视口滚到上一个 /
  /// 下一个提示符。字节不写 PTY；ghostty 会话有动作，alacritty 无动作。
  JumpMark {
    direction: zhimaterm_terminal::MarkDirection,
  },
  /// 悬停格的链接查询（UX-10–17 的 worker 半边）：视口坐标，worker 按
  /// 终端模型解析相对路径并去重上报。高频指针事件，队列满时丢弃——
  /// 下一次悬停自然覆盖。
  HoverCell {
    column: usize,
    row: usize,
  },
  /// 拖选延伸 + 边缘越界量（CORE-12 的生产入口）：column/row 已被视图
  /// 钳制到网格内，指针越出上/下缘时 row 取边缘行、overshoot 带越界
  /// 像素。同样高频、可丢弃。
  DragSelection {
    column: usize,
    row: usize,
    side: CellSide,
    overshoot: Option<zhimaterm_terminal::VerticalOvershoot>,
  },
  /// 显式关闭命令保留给测试与旧调用；UI 关闭走 shutdown，避免命令队列满时丢失。
  #[cfg_attr(not(test), allow(dead_code))]
  Close,
}

/// 会话终态的原因类别。类别用于结束文案与关闭确认分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitReason {
  /// 用户结束会话：关闭命令、worker 收尾后写端丢弃
  Closed,
  /// shell 正常退出（exit / 登出）
  ShellExit,
}

/// 会话终态：给用户看的说明与给 UI 决策的原因类别。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionExit {
  pub description: String,
  pub reason: ExitReason,
}

/// worker -> UI 的控制事件。画面帧走单独的通道，见 `SessionEvent::Frame`。
pub enum ControlEvent {
  Started,
  /// 复制请求的结果：有内容时是选中文本，无选中内容时为 None。
  SelectionCopied(Option<String>),
  /// 前台程序通过 OSC 0/2 设置的标题；空串表示恢复默认标题。
  Title(String),
  /// 前台程序响铃（BEL）。是否发声或闪烁由 UI 决定。
  Bell,
  /// 前台程序请求写入系统剪贴板（OSC 52；按 ADR-002 只放行写入）。
  ClipboardStore(String),
  /// 鼠标指针形状：程序接管鼠标时是箭头，否则终端区域用文本光标。
  Pointer(PointerShape),
  /// 本地会话的进程探针就绪（ADR-028）：句柄由面板随开合启停采样。
  /// 仅本地默认 Shell 会话发；WSL 会话不发。
  ProbeReady(zhimaterm_local::probe::ProbeHandle),
  /// 本地会话的前台进程探针就绪（关闭二次确认）：点击关闭那一刻用它查询
  /// shell 前台是否有子程序。仅本地会话发；Windows 不启用。
  ForegroundProbeReady(zhimaterm_local::pty::ForegroundProbe),
  /// 搜索反馈（ADR-015）：命中 / 无匹配 / 正则无效，供搜索条展示。
  /// 命中高亮不进这里，随下一帧到达。
  SearchResult(SearchOutcome),
  /// 本地 shell 的工作目录变化（ADR-039）：UI 记下它，随工作区落盘；
  /// 重启后用这个目录启动新 shell。WSL 不发。
  CwdChanged(std::path::PathBuf),
  /// 前台 Agent 的恢复记录（ADR-069）：Some = 已接受并落盘的新记录，
  /// None = 程序发送 clear 或用户丢弃，记录失效。仅本地宿主格会发。
  AgentSession(Option<AgentSessionRecord>),
  /// 桌面通知（OSC 9 / 777，ADR-078 CORE-22）：ghostty 会话由核心回调
  /// 产出；呈现归视图（阶段 2，D6），worker 只透传。
  Notify {
    title: String,
    body: String,
  },
  /// 进度上报（OSC 9;4，CORE-23）：侧栏会话行展示，视图消费。
  Progress(ProgressState),
  /// OSC 133 命令标记的当前全量列表（CORE-24）：跳转导航的输入。
  CommandMarks(std::sync::Arc<[CommandMark]>),
  /// 悬停处的链接解析结果（UX-10–17 的 worker 半边）：相对路径解析
  /// 归 worker（目录随会话 cwd 维护），`link` 为 None = 该处不是链接。
  /// `cell` 是查询时的视口坐标：视图必须用它校验成果仍属于当前悬停格，
  /// 迟到的旧回报不能挪到新格上生效。
  HoveredLink(HoveredLink),
  Exited(SessionExit),
  Failed(String),
}

/// 一次悬停解析的完整结果。`cell` 是 worker 查询时的视口坐标
/// `(column, row)`；与结果一起携带，让视图能拒绝换格后才到达的旧回报。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoveredLink {
  pub cell: (usize, usize),
  pub link: Option<zhimaterm_terminal::TerminalLink>,
}

/// OSC 9;4 的进度状态（与 terminal 的同名类型一一对应；CORE-23）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressState {
  Remove,
  Set { percent: Option<u8> },
  Error { percent: Option<u8> },
  Indefinite,
  Pause { percent: Option<u8> },
}

/// 一条 OSC 133 命令标记（CORE-24）。`line` 是「屏幕 + 滚动历史」行号
/// （0 = 历史最老一行）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandMark {
  pub line: usize,
  pub kind: CommandMarkKind,
  pub command: Option<std::sync::Arc<str>>,
  pub exit_code: Option<i32>,
}

/// OSC 133 命令标记的种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandMarkKind {
  PromptStart,
  InputStart,
  CommandStart,
  CommandEnd,
}

/// 鼠标指针形状。程序接管鼠标后点击属于程序，指针用箭头；否则提示这里
/// 可以选择文本。ADR-078 后扩展为能表达 OSC 22 的形状集合（CORE-26，
/// ghostty 会话由核心回调产出）：每个形状映射到一个视图层光标样式，
/// 没有对应样式的形状由视图回落默认箭头。`Arrow` / `Text` 仍是默认规则
/// 的两个出口（鼠标上报开 = 箭头，关 = 文本光标）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerShape {
  Arrow,
  Text,
  Pointer,
  Wait,
  Progress,
  Help,
  ContextMenu,
  Cell,
  Crosshair,
  VerticalText,
  Alias,
  Copy,
  Move,
  NoDrop,
  NotAllowed,
  Grab,
  Grabbing,
  AllScroll,
  ColResize,
  RowResize,
  NResize,
  EResize,
  SResize,
  WResize,
  NEResize,
  NWResize,
  SEResize,
  SWResize,
  EWResize,
  NSResize,
  NESWResize,
  NWSEResize,
  ZoomIn,
  ZoomOut,
}

/// UI 侧事件流：画面帧可被更新的一帧替换，控制事件一条都不会丢。
pub enum SessionEvent {
  Frame(TerminalSnapshot),
  Control(ControlEvent),
}

pub struct SessionEvents {
  frames: Receiver<TerminalSnapshot>,
  control: Receiver<ControlEvent>,
}

impl SessionEvents {
  /// 任一来源就绪即返回；两个来源都关闭时返回 None。
  ///
  /// 已关闭且取空的一侧要当成「永不就绪」：通道关闭后 `recv()` 会立刻返回 None，
  /// 直接并进 `or` 里的话，它每次都会抢先完成，同时就绪（甚至稍后到达）的失败、
  /// 退出事件就被永久挡住——连接失败会因此完全报不出来。
  pub async fn recv(&self) -> Option<SessionEvent> {
    loop {
      let frames_done = self.frames.is_closed() && self.frames.is_empty();
      let control_done = self.control.is_closed() && self.control.is_empty();
      if frames_done && control_done {
        return None;
      }

      let frames = async {
        if frames_done {
          std::future::pending().await
        } else {
          self.frames.recv().await.ok().map(SessionEvent::Frame)
        }
      };
      let control = async {
        if control_done {
          std::future::pending().await
        } else {
          self.control.recv().await.ok().map(SessionEvent::Control)
        }
      };

      // 等待过程中关闭的一侧会立刻返回 None——那只是「这一侧终结」，
      // 不是「事件流终结」：回到入口重新判定，另一侧的迟到事件
      // （如认证失败后的 Failed）才不会被丢给无人消费的通道
      if let Some(event) = smol::future::or(frames, control).await {
        return Some(event);
      }
    }
  }
}

/// 会话命令的发送结果。通道层的两态天然不同，调用方对它们的正确反应也不同：
/// 队列满是背压（等一等再发），通道关闭是会话终态（不再发）。
/// 焦点、鼠标按键与 resize 丢弃都不可自愈：焦点边沿不会自行重发，鼠标
/// press/release 丢失会让 worker 的选区/按键状态悬挂，几何不变也不会重发。
/// 这些命令因此统一带反馈，由调用方按输入 FIFO 重试。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandError {
  /// 命令队列有界且已满：worker 正在排空积压，稍后重试即可
  QueueFull,
  /// 命令通道已关闭：会话已进入终态，命令无处可送
  Closed,
}

impl std::fmt::Display for CommandError {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Self::QueueFull => write!(f, "命令队列已满：worker 正在排空积压"),
      Self::Closed => write!(f, "命令通道已关闭：会话已进入终态"),
    }
  }
}

impl std::error::Error for CommandError {}

impl Session {
  fn send(&self, command: SessionCommand) -> Result<(), CommandError> {
    self.inner.commands.try_send(command).map_err(|error| match error {
      TrySendError::Full(_) => CommandError::QueueFull,
      TrySendError::Closed(_) => CommandError::Closed,
    })
  }

  /// 上报按键。是否产生字节、产生什么字节由 worker 按当前终端模式决定。
  pub fn key(&self, key: KeyInput) -> Result<(), CommandError> {
    self.send(SessionCommand::Key(key))
  }

  /// 上报窗口焦点进入/离开。程序只在 FOCUS_IN_OUT 开启时写字节，但边沿本身
  /// 仍需可靠送达；队列满时由调用方保留并稍后重试。
  pub fn focus(&self, focused: bool) -> Result<(), CommandError> {
    self.send(SessionCommand::Focus(focused))
  }

  /// 粘贴走 worker，因为是否需要 bracketed paste 包裹由终端当前模式决定。
  pub fn paste(&self, text: String) -> Result<(), CommandError> {
    self.send(SessionCommand::Paste(text))
  }

  /// 上报鼠标手势。选区、滚动与鼠标协议上报都由 worker 决定；press/release
  /// 丢失会悬挂 worker 状态，因此投递结果如实交回调用方。
  pub fn mouse(&self, gesture: MouseGesture) -> Result<(), CommandError> {
    self.send(SessionCommand::Mouse(gesture))
  }

  /// 复制选区要走 worker 的滚动历史与选区语义；队列满时由调用方保留重试，
  /// 静默丢弃会让用户以为复制成功但剪贴板没有更新。
  pub fn copy_selection(&self) -> Result<(), CommandError> {
    self.send(SessionCommand::CopySelection)
  }

  /// IME 提交的文本按原样进入 PTY：这是"打字"，不是粘贴。
  pub fn input(&self, text: String) -> Result<(), CommandError> {
    self.send(SessionCommand::Input(text))
  }

  /// 上报格子几何变化。返回投递结果：队列满是背压，调用方应保留几何键
  /// 下次重发（静默丢弃会让终端模型与 PTY 永久停在旧尺寸，直到下次变化）。
  pub fn resize(&self, columns: usize, lines: usize, cell_width: u16, cell_height: u16) -> Result<(), CommandError> {
    self.send(SessionCommand::Resize {
      columns,
      lines,
      cell_width,
      cell_height,
    })
  }

  /// 在滚动历史与视口里搜索（ADR-015）。结果经 `ControlEvent::SearchResult`
  /// 回报，命中高亮随下一帧到达。
  pub fn search(&self, pattern: &str, regex: bool, direction: SearchDirection) -> Result<(), CommandError> {
    self.send(SessionCommand::Search {
      pattern: pattern.to_owned(),
      regex,
      direction,
    })
  }

  /// 切换配色方案。队列满时丢弃：主题是视觉
  /// 状态，下一次切换自然会覆盖，不值得为它阻塞或重试。
  pub fn set_theme(&self, scheme: std::sync::Arc<zhimaterm_base::theme::ColorScheme>) {
    let _ = self.inner.commands.try_send(SessionCommand::SetTheme(scheme));
  }

  /// 运行中调整终端参数（⌥ 语义、滚动历史上限）。队列满时丢弃：两者都是
  /// 幂等偏好，下一次调整自然会覆盖，不值得为它阻塞。
  pub fn set_params(&self, params: RuntimeParams) {
    let _ = self.inner.commands.try_send(SessionCommand::SetParams(params));
  }

  /// 运行中开关回滚持久化（ADR-039）。与设置类命令同口径，队列满时丢弃：
  /// 用户在终端刷屏的同时改设置是极少数场景，且下一次「应用」会重发同一结论。
  pub fn set_scrollback(&self, path: Option<std::path::PathBuf>) {
    let _ = self.inner.commands.try_send(SessionCommand::SetScrollback(path));
  }

  /// 用户确认恢复 Agent 会话（ADR-069）。这是显式动作，不丢命令：队列满
  /// 或会话已结束时如实报错，由视图回执。
  pub fn resume_agent(&self, record: AgentSessionRecord) -> Result<(), CommandError> {
    self.send(SessionCommand::ResumeAgent(record))
  }

  /// 丢弃本格的 Agent 恢复记录（用户「忽略」）。用户明确做了决定，队列满时
  /// 如实报错，避免「点了忽略、下次还问」。expected identity 防止迟到的
  /// 新报告被旧提示顺手删掉。
  pub fn discard_agent_record(&self, expected: AgentRecordIdentity) -> Result<(), CommandError> {
    self.send(SessionCommand::DiscardAgent(expected))
  }

  /// 运行中开关 Agent 记录：None = 停止写盘并删除本格文件。
  pub fn set_agent_record(&self, path: Option<std::path::PathBuf>) {
    let _ = self.inner.commands.try_send(SessionCommand::SetAgentRecord(path));
  }

  /// 关闭搜索条：清掉 worker 侧的匹配与高亮。
  pub fn clear_search(&self) {
    let _ = self.inner.commands.try_send(SessionCommand::ClearSearch);
  }

  /// 命令标记导航（UX-39–43）：视口滚到上一个 / 下一个提示符。显式
  /// 键位动作，与 `search` 同口径：队列满或会话已结束时如实报错。
  pub fn jump_mark(&self, direction: zhimaterm_terminal::MarkDirection) -> Result<(), CommandError> {
    self.send(SessionCommand::JumpMark { direction })
  }

  /// 上报悬停格（视口坐标）。worker 解析链接并按 `ControlEvent::
  /// HoveredLink` 去重回报。高频指针事件：队列满时丢弃，下一次悬停
  /// 自然覆盖（与鼠标手势同口径）。
  pub fn hover_cell(&self, column: usize, row: usize) {
    let _ = self.inner.commands.try_send(SessionCommand::HoverCell { column, row });
  }

  /// 上报拖选延伸（CORE-12）：column/row 已被钳制到网格内，指针越出
  /// 上/下缘时 overshoot 带越界像素。高频指针事件，丢弃口径同
  /// [`Session::hover_cell`]。
  pub fn drag_selection(
    &self,
    column: usize,
    row: usize,
    side: CellSide,
    overshoot: Option<zhimaterm_terminal::VerticalOvershoot>,
  ) {
    let _ = self.inner.commands.try_send(SessionCommand::DragSelection {
      column,
      row,
      side,
      overshoot,
    });
  }

  pub fn close(&self) {
    // 关闭不能挤命令队列：UI 关格时队列可能正积压，唤醒必须独立送达。
    let _ = self.inner.shutdown.try_send(());
  }
}

/// 启动会话线程并返回句柄与事件流。
pub fn spawn(config: SessionConfig) -> (Session, SessionEvents) {
  // 会话编号（ADR-075 §8）是日志里关联 UI 与 worker 的唯一线索：spawn/exit
  // 两行带它，线程上的其余日志靠下面的根 span 带它
  let number = config.number;
  log::info!(
    target: "zhimaterm_session",
    "session.spawn number={number} target=local backend={}",
    config.backend.name()
  );

  let (command_tx, command_rx) = smol::channel::bounded(COMMAND_QUEUE_CAPACITY);
  let (shutdown_tx, shutdown_rx) = smol::channel::bounded(SHUTDOWN_QUEUE_CAPACITY);
  let (frame_tx, frame_rx) = smol::channel::bounded(FRAME_QUEUE_CAPACITY);
  let (control_tx, control_rx) = smol::channel::bounded(CONTROL_QUEUE_CAPACITY);
  let session = Session {
    inner: Arc::new(HandleInner {
      commands: command_tx,
      shutdown: shutdown_tx,
    }),
  };

  thread::Builder::new()
    .name("zhimaterm-session".into())
    .spawn(move || {
      // 根 span：这条线程上的全部日志（含依赖库的）自带 session{number=N}；
      // worker 内 panic 时，报告的 span 栈也随之指到这个会话
      let _session = zhimaterm_base::span!("zhimaterm_session", "session", number);
      let started = std::time::Instant::now();
      // worker 的任何 panic 都必须变成 Failed 事件：静默崩溃会让会话
      // 永远停在"正在启动"，用户看不到任何失败原因
      let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        worker::run(config, command_rx, shutdown_rx, control_tx.clone(), frame_tx)
      }));
      let result = match &outcome {
        Ok(Ok(())) => "ok",
        Ok(Err(_)) => "failed",
        Err(_) => "panic",
      };
      match outcome {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
          log::error!(target: "zhimaterm_session", "session.failed error={error:#}");
          worker::emit_control(&control_tx, ControlEvent::Failed(format!("{error:#}")));
        }
        Err(panic) => {
          let message = panic
            .downcast_ref::<&str>()
            .map(|text| (*text).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "worker 崩溃（未知原因）".to_owned());
          // hook 已经写了带 backtrace 的 panic 报告；这里补一条会话侧上下文，
          // 让运行日志不依赖崩溃文件的文件名也能对上时间线。
          log::error!(target: "zhimaterm_session", "session.worker_panic message={message}");
          worker::emit_control(&control_tx, ControlEvent::Failed(format!("会话内部错误：{message}")));
        }
      }
      // 退出一行收口：原因行在前，这里给出结果与存活时长
      log::info!(
        target: "zhimaterm_session",
        "session.exit number={number} result={result} elapsed_ms={}",
        started.elapsed().as_millis()
      );
    })
    .expect("创建终端会话线程失败");

  (
    session,
    SessionEvents {
      frames: frame_rx,
      control: control_rx,
    },
  )
}

// 名字不用 `tests`：crate 根的 `mod tests` 留给 `tests/` 目录的门控 e2e 驱动。
#[cfg(test)]
mod session_tests {
  use std::sync::Arc;
  use std::time::Duration;

  use smol::channel::{TrySendError, bounded};

  use super::{
    ControlEvent, HandleInner, LocalShell, Session, SessionCommand, SessionEvent, SessionEvents, SessionTarget,
  };

  /// 关闭不能依赖可满的命令队列：队列积压时 shutdown 仍必须唤醒 worker。
  #[test]
  fn close_reaches_shutdown_channel_when_commands_are_full() {
    let (command_tx, command_rx) = bounded(1);
    let (shutdown_tx, shutdown_rx) = bounded(1);
    command_tx
      .try_send(SessionCommand::Focus(true))
      .expect("命令队列此时为空");
    assert!(matches!(
      command_tx.try_send(SessionCommand::Focus(false)),
      Err(TrySendError::Full(_))
    ));

    let session = Session {
      inner: Arc::new(HandleInner {
        commands: command_tx,
        shutdown: shutdown_tx,
      }),
    };
    session.close();

    assert!(shutdown_rx.try_recv().is_ok(), "关闭信号必须绕过已满的命令队列");
    assert!(
      matches!(command_rx.try_recv(), Ok(SessionCommand::Focus(true))),
      "关闭不是写进命令队列的"
    );
  }

  /// 来源标签（ADR-021）：默认本地 shell 是 本地Shell，一眼看出每格连的是哪。
  #[test]
  fn local_target_description_is_local() {
    assert_eq!(
      SessionTarget::Local {
        shell: LocalShell::Default { cwd: None }
      }
      .description(),
      "本地Shell"
    );
  }

  /// WSL 格的来源标签带发行版名（变体仅 Windows 存在，用例同门控）。
  #[cfg(windows)]
  #[test]
  fn wsl_target_description_names_distro() {
    assert_eq!(
      SessionTarget::Local {
        shell: LocalShell::Wsl { distro: "dev".into() }
      }
      .description(),
      "WSL · dev"
    );
  }

  /// 新会话继承的目录覆盖（ADR-054）：Default/Program 的启动目录可读可换；
  /// WSL 无宿主侧目录，`cwd` 恒 None 且 `with_cwd` 原样返回（变体仅
  /// Windows 存在，语义由同门控用例守住）。
  #[test]
  fn shell_cwd_is_readable_and_replaceable() {
    let shell = LocalShell::Default {
      cwd: Some("/from/settings".into()),
    };
    assert_eq!(shell.cwd(), Some(std::path::Path::new("/from/settings")));
    assert!(matches!(
        shell.with_cwd(Some("/inherited".into())),
        LocalShell::Default {
            cwd: Some(ref path)
        } if path == std::path::Path::new("/inherited")
    ));

    let program = LocalShell::Program {
      program: "/bin/zsh".into(),
      cwd: None,
    };
    assert_eq!(program.cwd(), None);
    assert!(matches!(
        program.with_cwd(Some("/inherited".into())),
        LocalShell::Program {
            program: ref p,
            cwd: Some(ref path)
        } if p == std::path::Path::new("/bin/zsh")
            && path == std::path::Path::new("/inherited")
    ));
  }

  /// WSL 无宿主侧目录：读恒 None、覆盖原样返回（ADR-054）。
  #[cfg(windows)]
  #[test]
  fn wsl_shell_has_no_host_cwd_and_ignores_override() {
    let wsl = LocalShell::Wsl { distro: "dev".into() };
    assert_eq!(wsl.cwd(), None);
    assert!(matches!(
        wsl.with_cwd(Some("C:\\ignored".into())),
        LocalShell::Wsl { ref distro } if distro == "dev"
    ));
  }

  /// 等待中单侧通道关闭不得终结事件流：worker 正常收尾时帧通道先关、
  /// 终态（Failed）后到——recv 若把「帧侧 None」当成流终结，迟到的终态
  /// 事件就再没人消费，连接失败永远显示不出来（UI 实测踩中）。
  #[test]
  fn late_control_event_after_frames_closed_is_still_delivered() {
    let (frame_tx, frame_rx) = bounded(1);
    let (control_tx, control_rx) = bounded(1);
    let events = SessionEvents {
      frames: frame_rx,
      control: control_rx,
    };

    // 先让 recv 进入等待（两路都开着），再按「帧通道先关、控制事件后到」收尾。
    // 发送用 try_send：smol 的 send 是异步 Future，不 await 就丢弃的话
    // 数据根本不会入队，测试会假失败
    let sender = std::thread::spawn(move || {
      std::thread::sleep(Duration::from_millis(50));
      drop(frame_tx);
      std::thread::sleep(Duration::from_millis(50));
      let _ = control_tx.try_send(ControlEvent::Bell);
      drop(control_tx);
    });

    let received = smol::block_on(events.recv());
    assert!(
      matches!(received, Some(SessionEvent::Control(ControlEvent::Bell))),
      "迟到的控制事件必须送达"
    );
    // 之后事件流才因两路终结而结束
    assert!(smol::block_on(events.recv()).is_none());
    sender.join().expect("发送线程应正常结束");
  }
}
