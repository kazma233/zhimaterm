//! 应用外壳状态：标签、分屏、会话事件泵、设置与连接域。
//!
//! 所有权口径（ADR-072）：
//! - 会话内核与终端状态仍只在 worker 内产生；UI 只读 [`TerminalSnapshot`]。
//! - 本模块持有可克隆的会话命令句柄、只读帧与界面信号，不持有 PTY/SSH 借用。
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
use zhimaterm_base::font;
use zhimaterm_base::theme::ColorScheme;
use zhimaterm_connections::connect::{FormError, target_of_saved_allow_prompt};
use zhimaterm_connections::connections::{SavedConnection, SavedSources};
use zhimaterm_connections::keychain;
use zhimaterm_local::probe::{ProbeEvent, ProbeHandle, ProbeSample};
use zhimaterm_recording::history::{ProgressUnit, SessionHistory, TaskItem, TaskState};
use zhimaterm_session::agent_hook::AgentHookStore;
use zhimaterm_session::sftp::SftpHandle;
use zhimaterm_session::{
  ControlEvent, ExitReason, ForwardFlow, ForwardId, ForwardRule, LocalShell, MonitorEvents, MonitorSample,
  PasswordAccount, Session, SessionConfig, SessionEvent, SessionEvents, SessionExit, SessionTarget, SshTarget,
  StartupSize, TrustRequest,
};
use zhimaterm_terminal::{SearchDirection, SearchOutcome, TerminalSnapshot};

use crate::panes::PaneTree;
use crate::settings::{self, Settings, SettingsValues};
use crate::workspace::{PaneId, SavedNode, SplitAxis, Workspace};

/// 左侧栏的三个段：会话列表、当前会话的运行信息、SFTP。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SidebarSegment {
  #[default]
  Sessions,
  Run,
  Sftp,
}

/// 界面模态。只放「开着哪一个」，表单草稿由各模态组件自持。
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum Modal {
  #[default]
  None,
  Settings,
  Connect,
  Theme,
  Shortcuts,
  History(usize),
  Trust(usize),
  Password(usize),
  /// 运行段的进程详情（entry id）：行数据在 `probe_selected`，与列表高亮同源。
  ProcessDetail(usize),
  #[cfg(windows)]
  WslManager,
  /// 给指定会话新增一条运行中转发规则。
  ForwardForm(usize),
  RenameTab(usize),
  /// 重命名远端条目：模态里「源 → 目标」都看得见（ADR-002，GPUI 基线）。
  SftpRename {
    entry: usize,
    row: RemoteRow,
  },
  /// 新建远端目录：模态内命名，落到当前路径（GPUI 基线）。
  SftpMkdir {
    entry: usize,
  },
  /// 删除远端条目的确认：文件/空目录直接删，非空目录递归（ADR-002）。
  SftpDelete {
    entry: usize,
    row: RemoteRow,
  },
  /// 传输确认：队首的待确认上传/下载，确认后逐个放行。
  SftpTransfer {
    entry: usize,
  },
  ConfirmClose {
    tab: usize,
    pane: Option<PaneId>,
  },
}

impl Modal {
  pub fn is_none(&self) -> bool {
    matches!(self, Modal::None)
  }
}

/// SSH 连接弹窗的两个视图（ADR-048）：列表是默认，编辑是显式进入的第二层。
/// 放在外壳状态里而不只放组件内，是为了让全局 Esc 在编辑视图「退一层」
/// 而不是关掉整个弹窗（ADR-048 §1）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ConnectView {
  #[default]
  List,
  Edit,
}

/// WSL 管理弹窗的三个视图（ADR-056）：分发版列表是默认，新增安装与分发版
/// 设置是管理页内叠起的子层。放外壳状态同 ConnectView 的理由：全局 Esc
/// 子层「退一层」回列表而不是直接关掉整个弹窗；nsh 没有 GPUI 的浮层栈，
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
  Ssh {
    host: String,
    port: u16,
    user: String,
  },
}

impl SessionKind {
  pub fn is_local(&self) -> bool {
    !matches!(self, SessionKind::Ssh { .. })
  }
}

/// 运行段的一行本地进程（树先根序，`depth` 是缩进层级）。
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

/// 进行中的 SFTP 传输。
#[derive(Clone, Debug, PartialEq)]
pub struct TransferRow {
  pub task: u64,
  pub done: u64,
  pub total: Option<u64>,
  pub current: Option<String>,
}

/// SFTP 浏览器的一行；按会话保存，切换会话不串路径与句柄。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRow {
  pub name: String,
  pub path: PathBuf,
  pub is_dir: bool,
  /// 符号链接：行首画「指向别处」的小箭头（GPUI 基线的 ⇱ 换 SVG）。
  pub is_symlink: bool,
  pub size: Option<u64>,
}

/// 侧栏右键菜单：会话行只有重命名；SFTP 行是下载/重命名/删除。
/// 位置是指针在窗口里的页面坐标，渲染由侧栏根部的统一菜单层消费。
#[derive(Clone, Debug, PartialEq)]
pub enum ContextMenu {
  SessionRename {
    tab: usize,
    x: f32,
    y: f32,
  },
  SftpEntry {
    entry: usize,
    row: RemoteRow,
    x: f32,
    y: f32,
  },
  /// SFTP 顶栏的统一上传入口：文件/文件夹两种选择共用一个按钮。
  SftpUpload {
    entry: usize,
    x: f32,
    y: f32,
  },
}

/// 每个 SSH 会话各自的 SFTP 浏览状态：路径、列表与确认层都按会话隔离。
#[derive(Clone, Copy)]
pub struct SftpViewState {
  pub path: Signal<PathBuf>,
  pub resolved: Signal<bool>,
  pub rows: Signal<Vec<RemoteRow>>,
  pub error: Signal<Option<String>>,
  pub loading: Signal<bool>,
  pub refresh: Signal<u64>,
  /// 待确认的传输队列：远端已存在的上传、本地已存在的下载都要先确认；
  /// 一次选多个文件时排队逐个确认，确认后从队首移除。
  pub transfers: Signal<Vec<PendingTransfer>>,
  /// 键盘选中的行下标（ADR-061 §2）：↑↓ 移动，点击不设选中——选中态是
  /// 键盘导航的落点，不是鼠标高亮；切目录即清。
  pub selected: Signal<Option<usize>>,
  /// 列表请求代号：迟到的 realpath/list 响应不能覆盖新目录。
  pub load_rev: Signal<u64>,
}

/// 一次等待确认的上传/下载。
#[derive(Clone, Debug, PartialEq)]
pub struct PendingTransfer {
  pub upload: bool,
  pub local: PathBuf,
  pub remote: PathBuf,
  /// 目录整树传输（合并语义，上传树不覆盖单文件）。
  pub tree: bool,
  pub overwrite: bool,
}

impl PendingTransfer {
  pub fn message(&self) -> String {
    let (from, to) = if self.upload {
      (self.local.display().to_string(), self.remote.display().to_string())
    } else {
      (self.remote.display().to_string(), self.local.display().to_string())
    };
    let action = match (self.upload, self.tree) {
      (true, true) => "上传文件夹（合并）",
      (true, false) => "上传文件",
      (false, true) => "下载文件夹",
      (false, false) => "下载文件",
    };
    let warning = if self.overwrite {
      "目标已存在，确认将覆盖。"
    } else {
      ""
    };
    format!("{action}：{from} → {to}{warning}")
  }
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

/// 运行中的一条转发规则及其瞬态状态。
#[derive(Clone, Debug, PartialEq)]
pub struct ForwardRuleView {
  pub rule: ForwardRule,
  pub listening: Option<u16>,
  pub failed: Option<String>,
  pub closed: bool,
  pub active: usize,
}

/// 运行段的监听端口行。
#[derive(Clone, Debug, PartialEq)]
pub struct PortRow {
  pub port: u16,
  pub pid: u32,
  pub addrs: Vec<String>,
}

/// 一个会话格的界面句柄与只读状态。
/// 历史容量截断：推入一个样本并把超出容量的旧样本从队首挤掉。
/// 曲线槽位是常量契约（2s×30 = 最近 1 分钟），抽成纯函数便于单测。
fn push_capped(queue: &mut std::collections::VecDeque<f32>, value: f32, slots: usize) {
  queue.push_back(value);
  while queue.len() > slots {
    queue.pop_front();
  }
}

pub struct SessionEntry {
  pub id: usize,
  pub kind: SessionKind,
  /// 建会话用的目标模板：分屏沿用同一来源（本地 shell/cwd 或 SSH 目标）。
  pub target: SessionTarget,
  pub source: String,
  pub session: Session,
  pub snapshot: Rc<RefCell<Option<TerminalSnapshot>>>,
  pub revision: Signal<u64>,
  pub title: Signal<String>,
  /// 前台程序响过铃且用户还没看过（看过即清）：侧栏行首的 🔔。
  pub bell_pending: Signal<bool>,
  /// 用户为连接起的显示名；OSC 标题不会覆盖它。
  pub display_name: Signal<Option<String>>,
  /// 前台程序通过 OSC 0/2 设置的标题。
  pub osc_title: Signal<Option<String>>,
  pub status: Signal<SessionStatus>,
  pub exit_reason: Signal<Option<ExitReason>>,
  pub cwd: Signal<Option<PathBuf>>,
  pub trust: Signal<Option<TrustRequest>>,
  pub password: Signal<Option<PasswordAccount>>,
  pub sftp: RefCell<Option<SftpHandle>>,
  /// 本地 shell 的前台进程探针：关闭确认要在点击时实时问它。
  pub foreground: RefCell<Option<Rc<zhimaterm_local::pty::ForegroundProbe>>>,
  pub sftp_ready: Signal<u64>,
  pub sftp_progress: Signal<Vec<TransferRow>>,
  pub monitor: Signal<Option<MonitorSample>>,
  pub monitor_error: Signal<Option<String>>,
  /// SSH 监控的 CPU/MEM 历史（30 槽，ADR-074 §6）：迷你曲线按拍推进。
  pub monitor_cpu_history: RefCell<VecDeque<f32>>,
  pub monitor_mem_history: RefCell<VecDeque<f32>>,
  /// 历史版本：曲线视图靠它重绘。
  pub monitor_history_rev: Signal<u64>,
  pub forward_rules: Signal<Vec<ForwardRuleView>>,
  pub forward_agent_error: Signal<Option<String>>,
  /// 运行段转发浮层是否展开（按会话隔离）。
  pub forward_open: Signal<bool>,
  /// 浮层里的「同时保存到连接」开关。
  pub forward_save: Signal<bool>,
  pub lang: Signal<Option<zhimaterm_session::LangStatus>>,
  pub probe: RefCell<Option<Rc<ProbeHandle>>>,
  pub probe_rows: Signal<Vec<ProcessRow>>,
  pub probe_ports: Signal<Vec<PortRow>>,
  pub probe_ports_error: Signal<Option<String>>,
  pub probe_error: Signal<Option<String>>,
  probe_generation: Rc<Cell<u64>>,
  pub agent_offer: Signal<Option<zhimaterm_session::agent::AgentSessionRecord>>,
  pub search_result: Signal<Option<SearchOutcome>>,
  pub history: RefCell<SessionHistory>,
  /// 历史条目版本：打开中的历史模态靠它刷新。
  pub history_rev: Signal<u64>,
  pub credential_id: Option<String>,
  /// 钥匙串自动应答只尝试一次：密码错时让用户看到密码框，不连续重试。
  password_auto_tried: Cell<bool>,
  /// 最后一次上报的几何：重复 resize 不再发；格像素进键，换字体也要重报。
  last_size: Cell<(usize, usize, u16, u16)>,
  /// 最后一次焦点上报值：切格/切标签/窗口失焦只发一次边沿。
  focus_report: Cell<Option<bool>>,
}

impl PartialEq for SessionEntry {
  fn eq(&self, other: &Self) -> bool {
    self.id == other.id
  }
}

impl SessionEntry {
  pub fn write(&self, data: &str) {
    let _ = self.session.write(data.as_bytes().to_vec());
  }

  /// 焦点上报只在边沿变化时发给 worker；worker 按 FOCUS_IN_OUT 决定是否写字节。
  pub fn report_focus(&self, focused: bool) {
    if self.focus_report.get() == Some(focused) {
      return;
    }
    self.focus_report.set(Some(focused));
    self.session.focus(focused);
  }

  /// 「看过即清」：激活标签或点击本格即清响铃标记。
  pub fn clear_bell(&self) {
    self.bell_pending.set(false);
  }

  /// 运行段是否需要提示：转发规则下发失败（含 agent 转发失败，ADR-067）。
  pub fn forward_attention(&self) -> bool {
    self.forward_agent_error.get().is_some() || self.forward_rules.get().iter().any(|view| view.failed.is_some())
  }

  /// 已结束的 SFTP 操作落入操作记录：任务事件与直接删除共用这一条写入路径。
  pub fn record_history(&self, item: TaskItem) {
    self.history.borrow_mut().record(item);
    self.history_rev.update(|rev| *rev += 1);
  }

  /// 监控样本进历史：容量 30 槽（2s×30 = 最近 1 分钟，GPUI 基线同款）。
  fn record_monitor_sample(&self, sample: &MonitorSample) {
    const SPARKLINE_SLOTS: usize = 30;
    {
      let mut cpu = self.monitor_cpu_history.borrow_mut();
      push_capped(&mut cpu, sample.cpu_percent, SPARKLINE_SLOTS);
      let mut mem = self.monitor_mem_history.borrow_mut();
      push_capped(&mut mem, sample.mem_percent().unwrap_or(0.0), SPARKLINE_SLOTS);
    }
    self.monitor_history_rev.update(|rev| *rev += 1);
  }

  /// 重连换监控通道即清空：曲线是新连接的历史，不接上一段。
  fn clear_monitor_history(&self) {
    self.monitor_cpu_history.borrow_mut().clear();
    self.monitor_mem_history.borrow_mut().clear();
    self.monitor_history_rev.update(|rev| *rev += 1);
  }

  pub fn resize(&self, columns: usize, rows: usize, cell_width: u16, cell_height: u16) {
    // 模型最低两列；nsh 只保证 1 列，边界在适配层抬到模型契约。
    let columns = columns.max(2);
    let rows = rows.max(1);
    let size = (columns, rows, cell_width, cell_height);
    if size == self.last_size.get() {
      return;
    }
    // 投递成功才记账：队列满时保留旧键，下一次几何变化会重发。
    if self.session.resize(columns, rows, cell_width, cell_height).is_ok() {
      self.last_size.set(size);
    }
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

  pub fn apply_theme(&self, scheme: Arc<ColorScheme>) {
    self.session.set_theme(scheme);
  }

  pub fn apply_params(&self, option_as_alt: bool, history: usize) {
    self.session.set_params(zhimaterm_session::RuntimeParams {
      option_as_alt,
      scrolling_history: history,
    });
  }

  pub fn sftp(&self) -> Option<SftpHandle> {
    self.sftp.borrow().clone()
  }

  /// 运行段展开时启动本地进程采样；幂等，重复调用只保留一个运行段。
  pub fn start_probe(&self) {
    if self.probe_generation.get() != 0 {
      return;
    }
    let Some(handle) = self.probe.borrow().as_ref().cloned() else {
      return;
    };
    let generation = self.probe_generation.get().wrapping_add(1).max(1);
    self.probe_generation.set(generation);
    let events = handle.start();
    let rows = self.probe_rows;
    let ports = self.probe_ports;
    let ports_error = self.probe_ports_error;
    let error = self.probe_error;
    let generation_cell = self.probe_generation.clone();
    spawn(async move {
      while let Some(event) = events.recv().await {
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
      if generation_cell.get() == generation {
        generation_cell.set(0);
      }
    });
  }

  pub fn stop_probe(&self) {
    if let Some(handle) = self.probe.borrow().as_ref() {
      handle.stop();
    }
    self.probe_generation.set(0);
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

  pub fn answer_password(&self, password: Option<String>) {
    self.session.answer_password(password);
    self.password.set(None);
  }

  pub fn answer_trust(&self, accept: bool) {
    self.session.trust_host(accept);
    self.trust.set(None);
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

  /// 任一格响过铃且未看过：侧栏行首的 🔔（ADR-074 §1）。
  pub fn has_bell(&self) -> bool {
    self.entries.borrow().values().any(|entry| entry.bell_pending.get())
  }

  /// 「切到这个标签就算看过」：激活标签清它全部格的响铃标记（GPUI 基线）。
  pub fn clear_bells(&self) {
    for entry in self.entries.borrow().values() {
      entry.bell_pending.set(false);
    }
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

  /// 关闭前是否需要确认：未结束的 SSH、备用屏全屏程序、本地前台子进程。
  pub fn needs_confirmation(&self, pane: Option<PaneId>) -> bool {
    self.confirmation_entries(pane).iter().any(|entry| {
      let ssh = matches!(entry.kind, SessionKind::Ssh { .. }) && !entry.status.get().is_over();
      let alt_screen = entry
        .snapshot
        .borrow()
        .as_ref()
        .is_some_and(|snapshot| snapshot.alt_screen);
      let foreground = entry.foreground.borrow().as_ref().is_some_and(|probe| probe.busy());
      ssh || alt_screen || foreground
    })
  }

  pub fn confirmation_sources(&self, pane: Option<PaneId>) -> Vec<String> {
    let mut sources: Vec<String> = self
      .confirmation_entries(pane)
      .iter()
      .filter_map(|entry| {
        let ssh = matches!(entry.kind, SessionKind::Ssh { .. }) && !entry.status.get().is_over();
        let alt_screen = entry
          .snapshot
          .borrow()
          .as_ref()
          .is_some_and(|snapshot| snapshot.alt_screen);
        let foreground = entry.foreground.borrow().as_ref().is_some_and(|probe| probe.busy());
        if ssh {
          Some(format!("SSH 会话 · {}", entry.source))
        } else if alt_screen {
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

/// 外壳全局状态。`Rc` 由根组件提供，视图通过 `use_context` 读取。
pub struct AppState {
  /// 会话/Tab 的 signal 必须在应用根 owner 下创建：从模态里打开的会话
  /// 不能随模态关闭被销毁（否则侧栏与终端 signal 立刻失效）。
  owner: Owner,
  pub tabs: Signal<Vec<Rc<Tab>>>,
  /// 活动标签 id。
  pub active: Signal<Option<usize>>,
  /// 分屏拓扑/焦点变化（树本身不可响应式）。
  pub layout_rev: Signal<u64>,
  pub sidebar: Signal<SidebarSegment>,
  pub filter: Signal<String>,
  pub modal: Signal<Modal>,
  /// SSH 连接弹窗当前视图；Esc 的「退一层」语义依赖它（见 [`ConnectView`]）。
  pub connect_view: Signal<ConnectView>,
  /// WSL 管理弹窗当前视图（见 [`WslView`]）。
  #[cfg(windows)]
  pub wsl_view: Signal<WslView>,
  /// WSL 安装镜像下拉展开时为真：Esc 先收下拉，与设置下拉同一让位口径。
  #[cfg(windows)]
  pub wsl_dropdown_open: Signal<bool>,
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
  /// 会话列表聚焦请求代数：⌘⇧E 切段后列表下一帧才挂载，根层 effect 按代数
  /// 重试（与 SFTP 列表聚焦同一模式）。
  pub session_list_focus_request: Signal<u64>,
  /// 侧栏右键锚定菜单：在应用根部 overlay 画「遮罩 + 指针处菜单」
  /// （ADR-074 §3）；开任何模态即收。
  pub context_menu: Signal<Option<ContextMenu>>,
  /// 会话列表容器是否持有键盘焦点（列表自身 on_focus/on_blur，非 focus-within）:
  /// 为真时终端格的自动对焦 effect 跳过，方向键切换会话焦点留在列表（ADR-061）。
  pub session_list_focused: Signal<bool>,
  /// 会话列表容器的元素句柄：⌘⇧E 聚焦列表用；列表随段切换重建，句柄随之更新。
  pub session_list_ref: RefCell<Option<ElementRef>>,
  /// 各格终端组件的句柄：键盘路径（Enter/Esc）把焦点交回聚焦格终端用。
  pub terminal_refs: RefCell<HashMap<(usize, PaneId), ComponentRef<Terminal>>>,
  /// SFTP 文件列表容器的元素句柄：进段把焦点交给列表（ADR-067 §5）。
  pub sftp_list_ref: RefCell<Option<ElementRef>>,
  /// 进段聚焦列表的请求代数：effect 统一处理（句柄未注册时等帧重试）。
  pub sftp_focus_request: Signal<u64>,
  pub workspace_error: Signal<Option<String>>,
  pub connections: RefCell<SavedSources>,
  pub saved_rev: Signal<u64>,
  pub probe_selected: Signal<Option<ProcessRow>>,
  pub probe_kill_confirm: Signal<Option<(usize, u32, Option<String>)>>,
  pub probe_entry: Cell<Option<usize>>,
  /// 运行段当前想要的 entry id（信号版，供 ProbeReady 到达时对账）。
  pub probe_wanted: Signal<Option<usize>>,
  sftp_views: RefCell<HashMap<usize, SftpViewState>>,
  pub font_size: Signal<f32>,
  pub font_family: Signal<Option<String>>,
  /// 界面字体（None = 系统默认）：根视图显式设置，避免被 nsh 的 host token
  /// 覆盖。
  pub ui_font_family: Signal<Option<String>>,
  pub line_height: Signal<f32>,
  /// ⌥ 作为 Alt：终端按键接管表按它决定 macOS 的 Option 文本键归属。
  pub option_as_alt: Signal<bool>,
  pub created: Cell<usize>,
  pub next_entry: Cell<usize>,
  pub toast_generation: Cell<u64>,
  /// 工作区落盘请求的代数：signal 驱动同帧合并（ADR-074 §8）。
  pub save_request: Signal<u64>,
}

impl AppState {
  /// 建状态并恢复工作区；必须在组件 owner 内调用（信号与后台任务的归属）。
  pub fn new() -> Rc<Self> {
    let owner = Owner::current();
    let (store, settings_error) = settings::Store::load();
    let settings = store.settings().cloned().unwrap_or_default();
    crate::ui_theme::apply_from_settings(&settings);
    zhimaterm_ui::scale::set_ui_font_size(settings.ui_font_size_or_default());
    if let Err(error) = AgentHookStore::set_enabled(settings.restore_agent_sessions_or_default()) {
      log::warn!(target: "zhimaterm_app", "agent_hook.gate_failed error={error:#}");
    }
    let font_size = settings.font_size_or_default();
    let font_family = settings.font_family.clone();
    let ui_font_family = settings.ui_font_family.clone();
    let state = Rc::new(Self {
      owner,
      tabs: signal(Vec::new()),
      active: signal(None),
      layout_rev: signal(0),
      sidebar: signal(SidebarSegment::Sessions),
      filter: signal(String::new()),
      modal: signal(Modal::None),
      connect_view: signal(ConnectView::List),
      #[cfg(windows)]
      wsl_view: signal(WslView::List),
      #[cfg(windows)]
      wsl_dropdown_open: signal(false),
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
      context_menu: signal(None),
      session_list_focused: signal(false),
      session_list_ref: RefCell::new(None),
      terminal_refs: RefCell::new(HashMap::new()),
      sftp_list_ref: RefCell::new(None),
      sftp_focus_request: signal(0),
      workspace_error: signal(None),
      connections: RefCell::new(SavedSources::load()),
      saved_rev: signal(0),
      probe_selected: signal(None),
      probe_kill_confirm: signal(None),
      probe_entry: Cell::new(None),
      probe_wanted: signal(None),
      sftp_views: RefCell::new(HashMap::new()),
      font_size: signal(font_size),
      font_family: signal(font_family),
      ui_font_family: signal(ui_font_family),
      line_height: signal(font::line_height(font_size)),
      option_as_alt: signal(settings.option_as_alt),
      created: Cell::new(0),
      next_entry: Cell::new(1),
      toast_generation: Cell::new(0),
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
    // 进 SFTP 段的列表聚焦：段内容挂载晚于 set_sidebar，句柄未注册就
    // 等下一帧再试（至多 5 帧，与终端格对焦重试同款）。
    let focus_state = state.clone();
    let focused_generation = Cell::new(0u64);
    effect(move || {
      let generation = focus_state.sftp_focus_request.get();
      if generation == focused_generation.get() {
        return;
      }
      focused_generation.set(generation);
      let list = *focus_state.sftp_list_ref.borrow();
      if let Some(list) = list {
        list.focus();
        return;
      }
      let retry_state = focus_state.clone();
      spawn(async move {
        for _ in 0..5 {
          next_frame().await;
          let list = *retry_state.sftp_list_ref.borrow();
          if let Some(list) = list {
            list.focus();
            break;
          }
        }
      });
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

  /// 取某会话的 SFTP 浏览状态；同一会话跨段切换与重绘都复用同一组 signal。
  /// 信号必须建在应用根 owner 下：本函数在段内容的 dynamic 区域里被调用，
  /// 区域 owner 随段切换销毁——跟着区域建的话，二次进段拿到的是已销毁的
  /// 信号，响应式内容全部死掉（生命周期语义见 Owner::run）。
  pub fn sftp_view(&self, entry_id: usize) -> SftpViewState {
    if let Some(view) = self.sftp_views.borrow().get(&entry_id) {
      return *view;
    }
    let view = self.owner.run(|| SftpViewState {
      path: signal(PathBuf::from("/")),
      resolved: signal(false),
      rows: signal(Vec::new()),
      error: signal(None),
      loading: signal(false),
      refresh: signal(0u64),
      transfers: signal(Vec::new()),
      selected: signal(None),
      load_rev: signal(0),
    });
    self.sftp_views.borrow_mut().insert(entry_id, view);
    view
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

  /// 当前会话的终端搜索：模式为空时清掉高亮。
  pub fn run_search(&self, direction: SearchDirection) {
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

  /// 关闭当前模态；需要答复的连接期询问按拒绝处理，避免 worker 永久阻塞。
  pub fn cancel_modal(&self) {
    // 下拉展开时 Esc 先收下拉（nsh 弹层自己处理）；模态保持。
    if self.settings_dropdown_open.get() {
      return;
    }
    match self.modal.get() {
      // 编辑是列表之下的第二层（ADR-048）：Esc 退一层回列表，而不是关弹窗
      Modal::Connect if self.connect_view.get() == ConnectView::Edit => {
        self.connect_view.set(ConnectView::List);
        return;
      }
      // WSL 子层（新增安装/分发版设置）同理退一层；镜像下拉展开时先收下拉
      #[cfg(windows)]
      Modal::WslManager => {
        if self.wsl_dropdown_open.get() {
          return;
        }
        if self.wsl_view.get() != WslView::List {
          self.wsl_view.set(WslView::List);
          return;
        }
      }
      Modal::Trust(id) => {
        if let Some(entry) = self.entry_by_id(id) {
          entry.answer_trust(false);
        }
      }
      Modal::Password(id) => {
        if let Some(entry) = self.entry_by_id(id) {
          entry.answer_password(None);
        }
      }
      Modal::ProcessDetail(_) => self.close_process_detail(),
      Modal::SftpTransfer { entry } => {
        self.sftp_view(entry).transfers.update(|queue| queue.clear());
      }
      _ => {}
    }
    // 右键菜单与模态互斥（ADR-074 §3）：模态关闭路径顺带收菜单。
    self.context_menu.set(None);
    self.modal.set(Modal::None);
  }

  pub fn close_search(&self) {
    self.search_open.set(false);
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
    if self.tabs.get().iter().any(|tab| tab.id == id) {
      self.active.set(Some(id));
      // 切到这个标签就算看过：清掉它全部格的响铃标记（GPUI 基线）。
      if let Some(tab) = self.active_tab() {
        tab.clear_bells();
      }
      self.layout_rev.update(|rev| *rev += 1);
      if self.search_open.get() {
        self.run_search(SearchDirection::Forward);
      }
      self.refresh_probe();
      self.request_save_workspace();
    }
  }

  /// ⌘⇧E：切回会话段并把焦点交给会话列表（ADR-061 §1）。切段后列表下一帧
  /// 才挂载，按请求代数走根层 effect 重试（与 SFTP 列表聚焦同一模式）。
  pub fn focus_session_list(&self) {
    self.set_sidebar(SidebarSegment::Sessions);
    self.session_list_focus_request.update(|generation| *generation += 1);
  }

  /// 把键盘焦点交给聚焦格的终端：首帧 API 未注册时按帧重查注册表（至多
  /// 5 帧，与格内自动对焦 effect 的重试同款）。
  pub fn focus_active_terminal(self: &Rc<Self>) {
    let retry_state = self.clone();
    spawn(async move {
      for _ in 0..5 {
        next_frame().await;
        let Some(term) = retry_state.active_tab().and_then(|tab| {
          let pane = tab.focused_pane();
          retry_state.terminal_refs.borrow().get(&(tab.id, pane)).cloned()
        }) else {
          continue;
        };
        if let Some(api) = term.api::<TerminalApi>() {
          api.focus();
          break;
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

  pub fn set_sidebar(&self, segment: SidebarSegment) {
    if self.sidebar.get() != segment {
      self.sidebar.set(segment);
      self.refresh_probe();
      // 进 SFTP 段把焦点交给文件列表（ADR-061 §2 / ADR-067 §5）：键盘用户
      // 进段即可上下选行；列表视图要等段内容挂载，句柄未注册就多等几帧。
      if segment == SidebarSegment::Sftp {
        self.focus_sftp_list();
      }
    }
  }

  /// 把焦点交给 SFTP 文件列表：实际聚焦由根层 effect 处理（ADR-061 §2）。
  pub fn focus_sftp_list(&self) {
    self.sftp_focus_request.update(|generation| *generation += 1);
  }

  /// 运行段的采样只跟着「当前段 + 活动会话」走：切走即停，切回来重开。
  fn refresh_probe(&self) {
    let wanted = if self.sidebar.get() == SidebarSegment::Run {
      self.active_entry()
    } else {
      None
    };
    let wanted_id = wanted.as_ref().map(|entry| entry.id);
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
    self.active.set(Some(tabs[next].id));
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

  /// 用表单装配好的完整 SSH 目标开新标签：目标、认证、转发、跳板一次交出去，
  /// 不再经过“保存的条目”中转，避免「仅连接」丢掉表单里的转发/跳板配置。
  pub fn connect_ssh_target(&self, target: SshTarget, name: Option<String>, credential_id: Option<String>) {
    let host = target.host.clone();
    let port = target.port;
    let user = target.user.clone();
    let entry = self.start_session_with_credential(
      SessionTarget::Ssh(target),
      SessionKind::Ssh { host, port, user },
      credential_id,
    );
    if let Some(name) = name.filter(|name| !name.trim().is_empty()) {
      entry.display_name.set(Some(name));
    }
    self.push_tab(entry);
  }

  /// 从保存的条目发起连接；记住的密码从钥匙串取。
  pub fn connect_saved(&self, saved: &SavedConnection) -> Result<(), String> {
    let password = if saved.remember_password {
      keychain::load(&saved.id).unwrap_or(None)
    } else {
      None
    };
    self.connect_saved_with_password(saved, password, None)
  }

  /// 从保存的条目连接，密码由表单给出（空 = 用已存凭据）。
  pub fn connect_saved_with_password(
    &self,
    saved: &SavedConnection,
    password: Option<String>,
    key_passphrase: Option<String>,
  ) -> Result<(), String> {
    let password = password.or_else(|| {
      if saved.remember_password {
        keychain::load(&saved.id).unwrap_or(None)
      } else {
        None
      }
    });
    let credential_id = saved.remember_password.then(|| saved.id.clone());
    // 允许主认证或跳板认证为空：空着的那一段由 worker 在连接期向 UI 要密码。
    // 不能为了问一次密码把保存的转发规则和跳板丢掉（列表直连也走完整目标）。
    let mut target = target_of_saved_allow_prompt(saved, password);
    target.auth.key_passphrase = key_passphrase.filter(|passphrase| !passphrase.is_empty());
    let entry = self.start_session_with_credential(
      SessionTarget::Ssh(target),
      SessionKind::Ssh {
        host: saved.host.clone(),
        port: saved.port,
        user: saved.user.clone(),
      },
      credential_id,
    );
    entry.display_name.set(Some(saved.display_name()));
    self.push_tab(entry);
    Ok(())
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
    self.layout_rev.update(|rev| *rev += 1);
    self.request_save_workspace();
    self.refresh_probe();
  }

  pub fn close_tab(&self, id: usize) {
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
        self.sftp_views.borrow_mut().remove(&entry.id);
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
    let Some(tab) = self.tabs.get().into_iter().find(|tab| tab.id == tab_id) else {
      return false;
    };
    let closed = tab.tree.borrow_mut().close(pane);
    if let Some(entry) = tab.entries.borrow_mut().remove(&pane) {
      entry.stop_probe();
      entry.close();
      self.sftp_views.borrow_mut().remove(&entry.id);
    }
    self.layout_rev.update(|rev| *rev += 1);
    // 关格可能把焦点挪到兄弟格（树内隐式移动），通知格焦点闭包。
    self.focus_rev.update(|rev| *rev += 1);
    if closed.is_none() {
      self.close_tab(tab.id);
      true
    } else {
      self.request_save_workspace();
      self.refresh_probe();
      false
    }
  }

  pub fn focus_pane(&self, tab_id: usize, pane: PaneId) {
    if let Some(tab) = self.tabs.get().into_iter().find(|tab| tab.id == tab_id) {
      tab.tree.borrow_mut().focus(pane);
      // 焦点切换只通知订阅 focus_rev 的闭包（格描边/焦点上报/自动对焦），
      // 不重建分屏树；搜索与探针随焦点走，照旧刷新。
      self.focus_rev.update(|rev| *rev += 1);
      if self.search_open.get() {
        self.run_search(SearchDirection::Forward);
      }
      self.refresh_probe();
    }
  }

  pub fn split(&self, axis: SplitAxis) {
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
    let target = match source_entry.target.clone() {
      SessionTarget::Local { shell } => SessionTarget::Local {
        shell: shell.with_cwd(cwd.clone()),
      },
      ssh => ssh,
    };
    let kind = match &target {
      SessionTarget::Local { .. } => match &source_entry.kind {
        #[cfg(windows)]
        SessionKind::Wsl { distro, .. } => SessionKind::Wsl {
          distro: distro.clone(),
          number: self.created.get() + 1,
        },
        _ => SessionKind::Local {
          number: self.created.get() + 1,
          cwd: cwd.clone(),
        },
      },
      SessionTarget::Ssh(ssh) => SessionKind::Ssh {
        host: ssh.host.clone(),
        port: ssh.port,
        user: ssh.user.clone(),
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

  /// 用同一目标重建一个已结束的格；本地会话沿用原回滚编号。
  pub fn reconnect_entry(&self, entry_id: usize) -> Result<(), String> {
    let mut found = None;
    for tab in self.tabs.get() {
      let pane = tab
        .entries
        .borrow()
        .iter()
        .find(|(_, entry)| entry.id == entry_id)
        .map(|(pane, _)| *pane);
      if let Some(pane) = pane {
        found = Some((tab, pane));
        break;
      }
    }
    let Some((tab, pane)) = found else {
      return Err("会话已不存在".to_owned());
    };
    let old = tab
      .entries
      .borrow()
      .get(&pane)
      .cloned()
      .ok_or_else(|| "会话已不存在".to_owned())?;
    let number = match &old.kind {
      SessionKind::Local { number, .. } => *number,
      SessionKind::Ssh { .. } => 0,
      #[cfg(windows)]
      SessionKind::Wsl { number, .. } => *number,
    };
    let name = old.display_name.get();
    old.stop_probe();
    old.close();
    self.sftp_views.borrow_mut().remove(&old.id);
    let entry = self.start_session_numbered(
      old.target.clone(),
      old.kind.clone(),
      old.credential_id.clone(),
      Some(number),
    );
    entry.display_name.set(name);
    tab.entries.borrow_mut().insert(pane, entry);
    self.layout_rev.update(|rev| *rev += 1);
    self.request_save_workspace();
    self.refresh_probe();
    Ok(())
  }

  // --- 会话事件泵 ---------------------------------------------------------

  fn start_session(&self, target: SessionTarget, kind: SessionKind) -> Rc<SessionEntry> {
    self.start_session_numbered(target, kind, None, None)
  }

  fn start_session_with_credential(
    &self,
    target: SessionTarget,
    kind: SessionKind,
    credential_id: Option<String>,
  ) -> Rc<SessionEntry> {
    self.start_session_numbered(target, kind, credential_id, None)
  }

  fn start_session_numbered(
    &self,
    target: SessionTarget,
    kind: SessionKind,
    credential_id: Option<String>,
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
        display_name: signal(None),
        osc_title: signal(None),
        status: signal(SessionStatus::Starting),
        exit_reason: signal(None),
        cwd: signal(None),
        trust: signal(None),
        password: signal(None),
        sftp: RefCell::new(None),
        foreground: RefCell::new(None),
        sftp_ready: signal(0),
        sftp_progress: signal(Vec::new()),
        monitor: signal(None),
        monitor_error: signal(None),
        monitor_cpu_history: RefCell::new(VecDeque::new()),
        monitor_mem_history: RefCell::new(VecDeque::new()),
        monitor_history_rev: signal(0),
        forward_rules: signal(Vec::new()),
        forward_agent_error: signal(None),
        forward_open: signal(false),
        forward_save: signal(false),
        lang: signal(None),
        probe: RefCell::new(None),
        probe_rows: signal(Vec::new()),
        probe_ports: signal(Vec::new()),
        probe_ports_error: signal(None),
        probe_error: signal(None),
        probe_generation: Rc::new(Cell::new(0)),
        agent_offer: signal(None),
        search_result: signal(None),
        history: RefCell::new(SessionHistory::new()),
        history_rev: signal(0),
        credential_id,
        password_auto_tried: Cell::new(false),
        last_size: Cell::new((0, 0, 0, 0)),
        focus_report: Cell::new(Some(false)),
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
    let modal = self.modal;
    let toast = self.toast;
    let probe_run = self.sidebar;
    let probe_wanted = self.probe_wanted;
    let entry_id = entry.id;
    let sftp_refresh = self.sftp_view(entry_id).refresh;
    let credential_id = entry.credential_id.clone();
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
            ControlEvent::TrustRequired(request) => {
              entry.trust.set(Some(request));
              if modal.get().is_none() {
                modal.set(Modal::Trust(entry_id));
              }
              set_timed_toast(toast, "SSH 主机密钥需要确认".into());
            }
            ControlEvent::PasswordRequired(account) => {
              let matches_target = matches!(
                &entry.kind,
                SessionKind::Ssh { host, port, user }
                  if *host == account.host && *port == account.port && *user == account.user
              );
              if matches_target
                && !entry.password_auto_tried.get()
                && let Some(id) = credential_id.as_deref()
              {
                entry.password_auto_tried.set(true);
                if let Ok(Some(password)) = keychain::load(id) {
                  entry.session.answer_password(Some(password));
                  continue;
                }
              }
              entry.password.set(Some(account));
              if modal.get().is_none() {
                modal.set(Modal::Password(entry_id));
              }
            }
            ControlEvent::SftpReady(handle, sftp_events) => {
              *entry.sftp.borrow_mut() = Some(handle);
              entry.sftp_ready.update(|ready| *ready += 1);
              let progress = entry.sftp_progress;
              let history_entry = entry.clone();
              spawn(async move {
                while let Some(event) = sftp_events.recv().await {
                  if let zhimaterm_session::sftp::SftpEvent::Progress(update) = event {
                    progress.update(|rows| {
                      if let Some(row) = rows.iter_mut().find(|row| row.task == update.task) {
                        row.done = update.done;
                        row.total = update.total;
                        row.current = update.current.clone();
                      } else {
                        rows.push(TransferRow {
                          task: update.task,
                          done: update.done,
                          total: update.total,
                          current: update.current.clone(),
                        });
                      }
                    });
                    continue;
                  }
                  if let zhimaterm_session::sftp::SftpEvent::Finished { task, outcome } = event {
                    progress.update(|rows| rows.retain(|row| row.task != task));
                    let (text, state) = match outcome {
                      zhimaterm_session::sftp::TaskOutcome::Completed(text) => {
                        (text.clone(), TaskState::Completed(text))
                      }
                      zhimaterm_session::sftp::TaskOutcome::Failed(text) => (text.clone(), TaskState::Failed(text)),
                      zhimaterm_session::sftp::TaskOutcome::Cancelled(text) => {
                        (text.clone(), TaskState::Cancelled(text))
                      }
                    };
                    // 失败才弹全局提示；成功留给列表刷新与操作记录，不再在
                    // 面板底部堆「已上传 …」这类成功回执。
                    if matches!(&state, TaskState::Failed(_)) {
                      set_timed_toast(toast, text.clone());
                    }
                    if matches!(&state, TaskState::Completed(_)) {
                      sftp_refresh.update(|tick| *tick += 1);
                    }
                    history_entry.record_history(TaskItem {
                      id: task,
                      label: text,
                      unit: ProgressUnit::Bytes,
                      done: 0,
                      total: None,
                      current: None,
                      state,
                      finished_at: Some(chrono::Local::now()),
                    });
                  }
                }
              });
            }
            ControlEvent::MonitorReady(monitor) => {
              // 重连换监控通道：曲线历史清空，不接上一段（ADR-074 §6）。
              entry.clear_monitor_history();
              Self::spawn_monitor(entry.clone(), monitor);
            }
            ControlEvent::ForwardReady(events) => {
              Self::spawn_forwards(entry.clone(), events);
            }
            ControlEvent::ProbeReady(handle) => {
              *entry.probe.borrow_mut() = Some(Rc::new(handle));
              if probe_run.get() == SidebarSegment::Run && probe_wanted.get() == Some(entry_id) {
                entry.start_probe();
              }
            }
            ControlEvent::LangStatus(lang) => entry.lang.set(Some(lang)),
            ControlEvent::SearchResult(result) => entry.search_result.set(Some(result)),
            ControlEvent::CwdChanged(cwd) => entry.cwd.set(Some(cwd)),
            ControlEvent::Exited(SessionExit { description, reason }) => {
              entry.status.set(SessionStatus::Exited(description));
              entry.exit_reason.set(Some(reason));
            }
            ControlEvent::Failed(message) => {
              entry.status.set(SessionStatus::Failed(message.clone()));
              set_timed_toast(toast, message);
            }
            ControlEvent::ForegroundProbeReady(probe) => {
              *entry.foreground.borrow_mut() = Some(Rc::new(probe));
            }
            ControlEvent::AgentSession(record) => entry.agent_offer.set(record),
            ControlEvent::Pointer(_) => {}
          },
        }
      }
      if !entry.status.get().is_over() {
        entry.status.set(SessionStatus::Disconnected("连接已断开".into()));
      }
    });
  }

  fn spawn_forwards(entry: Rc<SessionEntry>, events: zhimaterm_session::ForwardEvents) {
    let rules = match &entry.target {
      SessionTarget::Ssh(ssh) => ssh.forwards.clone(),
      SessionTarget::Local { .. } => Vec::new(),
    };
    let views = entry.forward_rules;
    let agent_error = entry.forward_agent_error;
    views.set(
      rules
        .into_iter()
        .map(|rule| ForwardRuleView {
          rule,
          listening: None,
          failed: None,
          closed: false,
          active: 0,
        })
        .collect(),
    );
    spawn(async move {
      while let Some(event) = events.recv().await {
        match event {
          zhimaterm_session::ForwardEvent::Listening { rule, port } => {
            views.update(|rules| {
              if let Some(view) = rules.iter_mut().find(|view| view.rule.id == rule) {
                view.listening = Some(port);
                view.failed = None;
                view.closed = false;
              }
            });
          }
          zhimaterm_session::ForwardEvent::ListenFailed { rule, reason } => {
            views.update(|rules| {
              if let Some(view) = rules.iter_mut().find(|view| view.rule.id == rule) {
                view.listening = None;
                view.failed = Some(reason);
              }
            });
          }
          zhimaterm_session::ForwardEvent::Closed { rule } => {
            views.update(|rules| {
              if let Some(view) = rules.iter_mut().find(|view| view.rule.id == rule) {
                view.listening = None;
                view.closed = true;
              }
            });
          }
          zhimaterm_session::ForwardEvent::ConnCount { rule, active } => {
            views.update(|rules| {
              if let Some(view) = rules.iter_mut().find(|view| view.rule.id == rule) {
                view.active = active;
              }
            });
          }
          zhimaterm_session::ForwardEvent::AgentForwardFailed { reason } => {
            agent_error.set(Some(reason));
          }
        }
      }
    });
  }

  fn spawn_monitor(entry: Rc<SessionEntry>, events: MonitorEvents) {
    let sample = entry.monitor;
    let error = entry.monitor_error;
    spawn(async move {
      while let Some(event) = events.recv().await {
        match event {
          zhimaterm_session::MonitorEvent::Sample(value) => {
            entry.record_monitor_sample(&value);
            sample.set(Some(value));
            error.set(None);
          }
          zhimaterm_session::MonitorEvent::Failed(message) => {
            error.set(Some(message));
            sample.set(None);
          }
        }
      }
    });
  }

  // --- 设置与主题 ---------------------------------------------------------

  pub fn apply_settings(&self, edited: &SettingsValues) -> Result<(), String> {
    let saved = self.settings.borrow_mut().apply(edited);
    let next = edited.to_settings(&self.settings_snapshot());
    self.font_size.set(edited.font_size);
    self.font_family.set(Some(edited.font_family.clone()));
    self.ui_font_family.set(edited.ui_font_family.clone());
    self.line_height.set(font::line_height(edited.font_size));
    zhimaterm_ui::scale::set_ui_font_size(edited.ui_font_size);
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
          SessionKind::Ssh { .. } => None,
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

  /// 运行中新增转发规则：id 按当前规则表递增，先下发 worker 再进 UI 表。
  pub fn add_forward(&self, entry_id: usize, flow: ForwardFlow) -> Result<(), String> {
    let Some(entry) = self.entry_by_id(entry_id) else {
      return Err("会话已关闭".to_owned());
    };
    let id = entry
      .forward_rules
      .get_untracked()
      .iter()
      .map(|view| view.rule.id)
      .max()
      .unwrap_or(0)
      + 1;
    let rule = ForwardRule { id, flow };
    entry
      .session
      .add_forward(rule.clone())
      .map_err(|error| error.to_string())?;
    entry.forward_rules.update(|rules| {
      rules.push(ForwardRuleView {
        rule,
        listening: None,
        failed: None,
        closed: false,
        active: 0,
      })
    });
    Ok(())
  }

  /// 运行中删除转发规则：worker 与 UI 表同时移除。
  pub fn remove_forward(&self, entry_id: usize, rule_id: ForwardId) -> Result<(), String> {
    let Some(entry) = self.entry_by_id(entry_id) else {
      return Err("会话已关闭".to_owned());
    };
    entry
      .session
      .remove_forward(rule_id)
      .map_err(|error| error.to_string())?;
    entry
      .forward_rules
      .update(|rules| rules.retain(|view| view.rule.id != rule_id));
    Ok(())
  }

  /// 把当前运行中的规则回写到同身份的保存连接（ADR-038）。
  pub fn persist_forwards(&self, entry_id: usize) -> Result<(), String> {
    let Some(entry) = self.entry_by_id(entry_id) else {
      return Err("会话已关闭".to_owned());
    };
    let SessionTarget::Ssh(target) = &entry.target else {
      return Err("本地会话没有可保存的转发规则".to_owned());
    };
    let forwards = entry
      .forward_rules
      .get_untracked()
      .iter()
      .map(|view| zhimaterm_connections::forward_rules::saved_forward(&view.rule.flow))
      .collect();
    self
      .connections
      .borrow_mut()
      .replace_forwards(&target.host, target.port, &target.user, forwards)?;
    self.saved_rev.update(|rev| *rev += 1);
    Ok(())
  }

  /// 打开 SSH 连接弹窗：恒落在已保存连接的列表（ADR-048）。
  pub fn open_connect(&self) {
    self.connect_view.set(ConnectView::List);
    self.modal.set(Modal::Connect);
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

  /// 打开进程详情模态：行来自运行段列表，选择信号与列表高亮共用。
  pub fn open_process_detail(&self, entry: usize, row: ProcessRow) {
    self.probe_kill_confirm.set(None);
    self.probe_selected.set(Some(row));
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
    self.wsl_view.set(WslView::List);
    self.wsl_dropdown_open.set(false);
    self.modal.set(Modal::WslManager);
  }

  /// 打开设置前重新读盘：外部修好损坏文件后不必重启即可解冻。
  pub fn open_settings(&self) {
    let (store, error) = settings::Store::load();
    *self.settings.borrow_mut() = store;
    self.settings_error.set(error);
    self.settings_dropdown_open.set(false);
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

  // --- 连接管理 -----------------------------------------------------------

  pub fn saved_connections(&self) -> Vec<SavedConnection> {
    self.connections.borrow().items().to_vec()
  }

  pub fn saved_error(&self) -> Option<String> {
    self.connections.borrow().error().map(str::to_owned)
  }

  /// 保存一条完整连接（名称/目标/认证引用/转发 agent/转发规则/跳板）。
  /// 口令写入钥匙串，明文不进配置文件；空口令沿用旧条目的 remember 标记。
  pub fn save_connection_entry(&self, mut connection: SavedConnection, password: Option<String>) -> Result<(), String> {
    let previous_remember = self
      .connections
      .borrow()
      .items()
      .iter()
      .find(|item| item.id == connection.id)
      .is_some_and(|item| item.remember_password);
    connection.remember_password = password.is_some() || previous_remember;
    let id = connection.id.clone();
    self
      .connections
      .borrow_mut()
      .with_store(|store| {
        if let Some(password) = &password {
          keychain::save(&id, password).map_err(|error| FormError::global(format!("{error:#}")))?;
        }
        store
          .save(connection)
          .map_err(|error| FormError::global(format!("{error:#}")))
      })
      .map_err(|error| match error {
        zhimaterm_connections::connections::StoreWriteError::Frozen => SavedSources::frozen_message().to_owned(),
        zhimaterm_connections::connections::StoreWriteError::Rejected(error) => error.message,
      })?;
    self.saved_rev.update(|rev| *rev += 1);
    Ok(())
  }

  pub fn remove_saved(&self, id: &str) -> Result<(), String> {
    let index = self
      .connections
      .borrow()
      .items()
      .iter()
      .position(|item| item.id == id)
      .ok_or_else(|| "连接不存在".to_owned())?;
    self.connections.borrow_mut().remove(index)?;
    if let Err(error) = keychain::delete(id) {
      return Err(format!("{error:#}"));
    }
    self.saved_rev.update(|rev| *rev += 1);
    Ok(())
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
    // 活动下标必须相对“真正写入”的标签列表：SSH 标签会被裁掉。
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
      self.active.set(tabs.get(active).map(|tab| tab.id));
    }
    self.layout_rev.update(|rev| *rev += 1);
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
          None,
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
      let entry = self.start_session_numbered(target, SessionKind::Local { number, cwd }, None, Some(number));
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
    let generation = self.toast_generation.get() + 1;
    self.toast_generation.set(generation);
    self.toast.set(Some(message.into()));
    let signal = self.toast;
    set_timeout(std::time::Duration::from_secs(4), move || {
      if signal.get().is_some() {
        signal.set(None);
      }
    });
  }
}

/// 远端文件/目录名：不为空、不是 `.`/`..`、不含路径分隔符。
pub fn valid_remote_name(text: &str) -> Option<&str> {
  let name = text.trim();
  (!name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\'])).then_some(name)
}

/// 会话名归一化：空串/纯空白 = 恢复自动标题。
fn normalized_tab_name(text: &str) -> Option<String> {
  let trimmed = text.trim();
  (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn set_timed_toast(toast: Signal<Option<String>>, message: String) {
  toast.set(Some(message.clone()));
  let signal = toast;
  set_timeout(std::time::Duration::from_secs(4), move || {
    if signal.get().as_deref() == Some(message.as_str()) {
      signal.set(None);
    }
  });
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

/// 布局叶 → 持久化节点的递归映射；SSH 叶被剔除，兄弟子树顶位。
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
        SessionKind::Ssh { .. } => None,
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
  use super::{normalized_tab_name, push_capped, restore_spec};
  use crate::workspace::{LayoutSpec, SavedNode};
  use std::collections::VecDeque;

  #[test]
  fn monitor_history_keeps_the_latest_30_slots() {
    const SLOTS: usize = 30;
    let mut queue = VecDeque::new();
    for sample in 0..(SLOTS + 10) {
      push_capped(&mut queue, sample as f32, SLOTS);
    }
    assert_eq!(queue.len(), SLOTS, "容量恒为 30 槽");
    assert_eq!(queue.front(), Some(&10.0), "最早的样本被挤出");
    assert_eq!(queue.back(), Some(&39.0), "最新样本在队尾");
  }

  #[test]
  fn tab_names_trim_and_empty_restores_the_automatic_title() {
    assert_eq!(normalized_tab_name("  build  "), Some("build".to_owned()));
    assert_eq!(normalized_tab_name("   "), None);
    assert_eq!(normalized_tab_name(""), None);
  }

  #[test]
  fn pending_transfer_message_names_the_operation_and_overwrite() {
    let upload = super::PendingTransfer {
      upload: true,
      local: std::path::PathBuf::from("/tmp/a.txt"),
      remote: std::path::PathBuf::from("/home/a.txt"),
      tree: false,
      overwrite: true,
    };
    let message = upload.message();
    assert!(message.contains("上传文件"));
    assert!(message.contains("→"));
    assert!(message.contains("覆盖"));

    let download = super::PendingTransfer {
      upload: false,
      local: std::path::PathBuf::from("/tmp/src"),
      remote: std::path::PathBuf::from("/home/src"),
      tree: true,
      overwrite: false,
    };
    assert!(download.message().contains("下载文件夹"));
  }

  #[test]
  fn remote_names_reject_path_separators_and_dot_entries() {
    assert_eq!(super::valid_remote_name(" src "), Some("src"));
    assert_eq!(super::valid_remote_name(""), None);
    assert_eq!(super::valid_remote_name("."), None);
    assert_eq!(super::valid_remote_name(".."), None);
    assert_eq!(super::valid_remote_name("a/b"), None);
    assert_eq!(super::valid_remote_name("a\\b"), None);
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
