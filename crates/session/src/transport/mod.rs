//! 会话传输层：worker 只认「读、写、改尺寸、判断远端是否结束」这四件事。
//!
//! 当前只有本地 PTY 一种实现（SSH 已移除，ADR-079）；worker 的循环、终端
//! 模型、帧节流与协议对传输层完全无感，将来新增后端不需要动终端语义。

use std::io::{Read, Write};

use anyhow::Result;

pub(super) mod local;

/// 连接建立时就绪的附带产物：worker 经控制事件一次性交给 UI。`exit_signal`
/// 不在这里——它是本地传输的中断信号源，不是事件，由
/// [`Transport::set_exit_signal`] 单独挂载。
#[derive(Default)]
pub(super) struct SessionExtras {
  /// 本地默认 Shell 会话的进程探针句柄（ADR-028）；其余会话为 None。
  pub probe: Option<zhimaterm_local::probe::ProbeHandle>,
  /// 本地会话的前台进程探针（关闭二次确认）：UI 点击关闭那一刻用它查询
  /// shell 前台是否有子程序。Windows 会话为 None。
  pub foreground_probe: Option<zhimaterm_local::pty::ForegroundProbe>,
  /// 本地 shell 的 PID（ADR-039）：worker 定时读它的工作目录并持久化。
  /// WSL 为 None（目录在子系统里，宿主侧读不到）。
  pub shell_pid: Option<u32>,
  /// Windows 宿主 shell 的 ConPTY 开机标题（spawn 的 exe 绝对路径）：conhost
  /// 把控制台标题初始化为该值并经 OSC 0 上报，它是终端基础设施的默认值而
  /// 非前台程序设置的标题，worker 对等值标题按重置处理（ADR-053）。程序显式
  /// 设回同一串（vim 还原进入前标题）同样回落默认。WSL 未观察到遮蔽，
  /// 为 None。
  pub boot_title: Option<String>,
  /// 本地宿主格的 OSC 7577 token（ADR-069）：与 PTY 首个进程环境里的
  /// `OSC7577_TOKEN` 同值，worker 用它验报告 MAC。WSL 为 None。
  pub osc7577_token: Option<String>,
}

/// 一次会话的数据通路。读端与写端分别被读线程和主循环独占，
/// 控制端只在主循环里使用，因此三部分之间不需要加锁。
pub(super) struct Transport {
  /// 阻塞读；读到 0 表示流结束
  pub reader: Box<dyn Read + Send>,
  /// 所有发往子进程的字节都写这里
  pub writer: Box<dyn Write + Send>,
  control: Box<dyn Control + Send>,
  /// 连接建立时就绪的附带产物，由 worker 取出后经控制事件交给 UI。
  extras: SessionExtras,
  /// 子进程退出信号：Windows ConPTY 在子进程退出后 master 的 EOF 可能长期
  /// 不到达，worker 需要它做唤醒源（一次性，收到即失效）。其余平台为 None。
  exit_signal: Option<smol::channel::Receiver<()>>,
}

/// 尺寸与生命周期控制。
pub(super) trait Control: Send {
  /// 终端尺寸变化。像素尺寸来自 UI 实测的格尺寸，程序会用它算图片与字体比例。
  fn resize(&mut self, columns: usize, lines: usize, cell_size: (u16, u16)) -> Result<()>;

  /// 子进程是否已结束（shell 终态）。
  fn poll_exit(&mut self) -> Result<Option<super::SessionExit>>;

  /// 终止并回收底层资源。调用后不再有读写。
  fn shutdown(self: Box<Self>);
}

impl Transport {
  /// 三个数据端 + 连接期附带产物一次装配：附带产物不再有挂载中间态。
  pub(super) fn new(
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    control: Box<dyn Control + Send>,
    extras: SessionExtras,
  ) -> Self {
    Self {
      reader,
      writer,
      control,
      extras,
      exit_signal: None,
    }
  }

  /// 挂上子进程退出信号：只有本地传输层会调用。
  pub(super) fn set_exit_signal(&mut self, signal: smol::channel::Receiver<()>) {
    self.exit_signal = Some(signal);
  }

  pub(super) fn take_exit_signal(&mut self) -> Option<smol::channel::Receiver<()>> {
    self.exit_signal.take()
  }

  /// 把读端交给读线程独占：worker 之后不再持有它。
  pub(super) fn take_reader(&mut self) -> Box<dyn Read + Send> {
    std::mem::replace(&mut self.reader, Box::new(std::io::empty()))
  }

  /// 把写端交给主循环独占；返回 None 之前一直可写。
  pub(super) fn take_writer(&mut self) -> Box<dyn Write + Send> {
    std::mem::replace(&mut self.writer, Box::new(std::io::sink()))
  }

  /// 把连接期附带产物交给 worker 转发给 UI。
  pub(super) fn take_extras(&mut self) -> SessionExtras {
    std::mem::take(&mut self.extras)
  }

  pub(super) fn resize(&mut self, columns: usize, lines: usize, cell_size: (u16, u16)) -> Result<()> {
    self.control.resize(columns, lines, cell_size)
  }

  pub(super) fn poll_exit(&mut self) -> Result<Option<super::SessionExit>> {
    self.control.poll_exit()
  }

  /// 拿走控制端做收尾：关闭会话时用它终止子进程。
  pub(super) fn control(self) -> Box<dyn Control + Send> {
    self.control
  }
}

/// 打开一个会话的传输层。
pub(super) fn open(
  target: &super::SessionTarget,
  columns: usize,
  lines: usize,
  number: usize,
  cwd_integration: bool,
) -> Result<Transport> {
  let super::SessionTarget::Local { shell } = target;
  local::open(columns, lines, shell, number, cwd_integration)
}
