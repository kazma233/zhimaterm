//! SSH pump：独占 russh 会话的照看线程——连接期（握手、主机信任、认证、开 shell）
//! 与运行期（shell 收发、尺寸变化、结束检测、SFTP、监控与转发）都在这一条线程、
//! 同一个 tokio current-thread 运行时上（ADR-005/077）。
//!
//! 运行时必须在本线程创建：跨线程搬移运行时会让 IO 与定时器驱动留在原线程，会话
//! 从此只写得出去、读不回来（实测过的坑）。
//!
//! 主循环是 `select!`：shell 读、shell 写、监控与转发是它持有的任务；请求-响应型
//! SFTP 命令（列目录、stat 等）在命令分支里就地 await，各有 5 秒预算；传输任务归
//! 单独的一组任务（`Transfers`）。终止只走一条路——主循环得出会话终态、触发
//! 「会话结束」令牌并返回，线程随即释放运行时，任务、通道与 socket 一并回收。

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use russh::{ChannelMsg, ChannelReadHalf, Disconnect};
use russh_sftp::client::SftpSession;
use smol::channel::{Receiver, Sender};
use tokio::io::AsyncWrite;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::auth::{DisconnectCause, HandlerFindings};
use super::sftp::Sftp;
use super::{ConnectBudget, ConnectEvent, Established, connect_loop};
use crate::sftp::{SftpCommand, SftpEvent, SftpHandle, TaskId};
use crate::transport::forward;
use crate::transport::monitor;
use crate::transport::sftp_task::{self, SftpRemoteFs};
use crate::transport::{Control, SessionExtras, Transport};
use crate::{ExitReason, ForwardRule, SessionExit, SshTarget};

/// pump ↔ worker 的字节队列深度：队列满即等待，shell 读端不会无限堆积。
pub(super) const PIPE_CAPACITY: usize = 64;
/// 监控事件通道深度：只有 2 秒一个的样本，事件满了丢弃等下一拍。
const MONITOR_EVENT_CAPACITY: usize = 8;
/// 会话结束时给传输任务上报终态与清理的宽限；超时即随运行时一起释放。
const TRANSFER_END_GRACE: Duration = Duration::from_secs(2);
/// 等断连原因回调就位的上限：russh 先关通道队列、后调 `disconnected`，不等这一下
/// keepalive 判死会被说成笼统的「连接已断开」。
const DISCONNECT_NOTE_WAIT: Duration = Duration::from_secs(2);
/// 窗口尺寸变更的单次预算：写不动就跳过这次 resize，绝不占住主循环。
const RESIZE_BUDGET: Duration = Duration::from_millis(500);
/// 告别包的预算：它只是让服务端读到明确的断开原因；对端黑洞时不能为它无限等。
const FAREWELL_BUDGET: Duration = Duration::from_secs(1);

/// pump 与 worker 之间的控制命令。
enum PumpCommand {
  Resize {
    columns: usize,
    lines: usize,
    cell_size: (u16, u16),
  },
  Close,
}

/// shell 侧发生的事，由 shell 读写任务报给主循环；主循环据此得出会话终态。
enum ShellEvent {
  /// 远端 shell 结束（带 exit-status 时原样带出）
  Exited(Option<u32>),
  /// 通道队列在 EOF 之前关闭：整条连接没了
  Broken,
  /// worker 侧已不再消费或供给：会话已关闭
  WorkerGone,
}

/// pump 的终态：会话（连接）结束的说明与原因；`None` 表示连接还在。
#[derive(Default)]
struct PumpState {
  exit: Option<SessionExit>,
}

struct SshControl {
  commands: Sender<PumpCommand>,
  state: Arc<Mutex<PumpState>>,
  /// pump 线程退出时发一次：收尾用它确认运行时已释放（线程句柄在 worker 侧拿不到）
  finished: Receiver<()>,
}

impl Control for SshControl {
  fn resize(&mut self, columns: usize, lines: usize, cell_size: (u16, u16)) -> Result<()> {
    // 尺寸可合并：队列满就丢，下一帧的尺寸仍然是可信的最新值
    let _ = self.commands.try_send(PumpCommand::Resize {
      columns,
      lines,
      cell_size,
    });
    Ok(())
  }

  fn poll_exit(&mut self) -> Result<Option<SessionExit>> {
    let state = self.state.lock().expect("pump 状态锁不可用");
    Ok(state.exit.clone())
  }

  fn shutdown(self: Box<Self>) {
    // 入队即可唤醒 pump 的 select 主循环（它正等着命令或 shell 事件）
    let _ = self.commands.send_blocking(PumpCommand::Close);
    // 等运行期退出；写端随线程结束关闭时 recv 也会返回错误，同样是「已退出」
    let _ = self.finished.recv_blocking();
  }
}

/// 起 pump 线程：运行时、连接期与运行期都在线程内完成（见模块头）。
#[allow(clippy::too_many_arguments)] // 装配参数逐项列清比打包成结构体更好读
pub(super) fn spawn(
  target: SshTarget,
  columns: usize,
  lines: usize,
  number: usize,
  events: Sender<ConnectEvent>,
  answers: Receiver<bool>,
  finished_tx: Sender<()>,
  finished_rx: Receiver<()>,
) -> Result<()> {
  std::thread::Builder::new()
    .name("zhimaterm-ssh-pump".into())
    .spawn(move || {
      run(target, columns, lines, number, events, answers, finished_rx);
      // 退出即通知：worker 的收尾据此确认运行时已释放
      let _ = finished_tx.send_blocking(());
    })
    .context("创建 SSH pump 线程失败")?;
  Ok(())
}

/// pump 线程的全部工作：建运行时 → 连接 → 交接传输层 → 运行期 → 写终态。
fn run(
  target: SshTarget,
  columns: usize,
  lines: usize,
  number: usize,
  events: Sender<ConnectEvent>,
  answers: Receiver<bool>,
  finished: Receiver<()>,
) {
  // 会话根 span（ADR-075 §8）：pump 线程上的事件与依赖库日志同样带
  // session{number=N}，多会话并发时可归因
  let _session = zhimaterm_base::span!("zhimaterm_session", "session", number);
  let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
    Ok(runtime) => runtime,
    Err(error) => {
      let _ = events.send_blocking(ConnectEvent::Failed(
        anyhow::Error::new(error).context("创建 SSH 运行时失败"),
      ));
      return;
    }
  };
  let mut budget = ConnectBudget::new(target.behavior.connect_timeout);
  let established = match runtime.block_on(connect_loop(&target, columns, lines, &mut budget, &events, &answers)) {
    Ok(established) => established,
    Err(error) => {
      let _ = events.send_blocking(ConnectEvent::Failed(error));
      return;
    }
  };

  // 传输层的三端与附带产物先装配好交给 worker，主循环随后接管会话本身
  let (transport, wiring) = match Wiring::build(established, target.forwards, finished) {
    Ok(built) => built,
    Err(error) => {
      let _ = events.send_blocking(ConnectEvent::Failed(error));
      return;
    }
  };
  if events.send_blocking(ConnectEvent::Ready(Box::new(transport))).is_err() {
    // worker 已经不要这个会话了（用户在连接期关掉了标签）：不再进入运行期
    return;
  }

  zhimaterm_base::event!("zhimaterm_session", "ssh.pump_started");
  let _exit = runtime.block_on(pump_loop(wiring));
  // 先释放运行时：主循环触发过取消令牌，这里把剩余任务与通道一并确定性回收
  drop(runtime);
}

/// pump 与 worker / UI / 主循环之间的全部通道与终态。
struct Wiring {
  state: Arc<Mutex<PumpState>>,
  established: Established,
  forwards: Vec<ForwardRule>,
  incoming: Sender<Vec<u8>>,
  outgoing: Receiver<Vec<u8>>,
  commands: Receiver<PumpCommand>,
  sftp_commands: Receiver<SftpCommand>,
  sftp_events: Sender<SftpEvent>,
  monitor_events: Sender<crate::MonitorEvent>,
  forward_events: Sender<crate::ForwardEvent>,
}

impl Wiring {
  /// 建全部通道，并把 worker 侧的三端与附带产物包成传输层交出去。
  fn build(established: Established, forwards: Vec<ForwardRule>, finished: Receiver<()>) -> Result<(Transport, Self)> {
    let (incoming_tx, incoming_rx) = smol::channel::bounded(PIPE_CAPACITY);
    let (outgoing_tx, outgoing_rx) = smol::channel::bounded(PIPE_CAPACITY);
    let (command_tx, command_rx) = smol::channel::bounded(PIPE_CAPACITY);
    let (sftp_handle, sftp_events_tx, sftp_events, sftp_rx) = SftpHandle::open();
    let (monitor_tx, monitor_rx) = smol::channel::bounded(MONITOR_EVENT_CAPACITY);
    let (forward_events_tx, forward_events_rx) = forward::forward_events_channel();
    let state = Arc::new(Mutex::new(PumpState::default()));

    let transport = Transport::new(
      Box::new(ChannelReader {
        incoming: incoming_rx,
        pending: Vec::new(),
      }),
      Box::new(ChannelWriter { outgoing: outgoing_tx }),
      Box::new(SshControl {
        commands: command_tx,
        state: state.clone(),
        finished,
      }),
      SessionExtras {
        sftp: Some((sftp_handle, sftp_events)),
        monitor: Some(crate::MonitorEvents(monitor_rx)),
        forward: Some(crate::ForwardEvents(forward_events_rx)),
        probe: None,
        foreground_probe: None,
        shell_pid: None,
        boot_title: None,
        osc7577_token: None,
      },
    );

    let wiring = Self {
      state,
      established,
      forwards,
      incoming: incoming_tx,
      outgoing: outgoing_rx,
      commands: command_rx,
      sftp_commands: sftp_rx,
      sftp_events: sftp_events_tx,
      monitor_events: monitor_tx,
      forward_events: forward_events_tx,
    };
    Ok((transport, wiring))
  }
}

/// 会话主循环：照看 shell 双向数据、命令、SFTP 命令与传输任务、监控与转发，
/// 得出会话终态后返回。
async fn pump_loop(wiring: Wiring) -> SessionExit {
  let Wiring {
    state,
    established,
    forwards,
    incoming,
    outgoing,
    commands,
    sftp_commands,
    sftp_events,
    monitor_events,
    forward_events,
  } = wiring;
  let Established {
    handle,
    shell,
    findings,
  } = established;
  let events = sftp_task::Events::new(sftp_events.clone());
  let sftp = Sftp::new(handle.clone());
  let ended = CancellationToken::new();
  // 基础设施任务（shell、监控、转发）：会话结束由主循环统一取消
  let mut tasks: JoinSet<()> = JoinSet::new();
  // 传输任务单独一组：它们需要上报终态，结束时还要回收取消令牌
  let mut transfers = Transfers::new(events.clone(), ended.clone());
  let (shell_event_tx, shell_events) = smol::channel::bounded(4);
  let (read_half, write_half) = shell.split();
  let write_half = Arc::new(write_half);
  // 主循环留一份读端发送句柄：shell 读任务退出时会丢掉它自己那份，若这里不持有，
  // worker 的输出流会先于会话终态 EOF，于是把「远端 shell 退出」误报成「输出流已关闭」。
  // 只有本函数返回（终态已写进共享状态）才释放
  let incoming_hold = incoming.clone();
  tasks.spawn(shell_reader(read_half, incoming, shell_event_tx.clone()));
  tasks.spawn(shell_writer(
    Box::pin(write_half.make_writer()),
    outgoing,
    ended.clone(),
    shell_event_tx,
  ));
  // 监控与转发都是 pump 运行时上的任务：监控不再占连接期（ADR-013 修订），
  // 转发按规则各起 accept 任务（ADR-011 修订）
  tasks.spawn(monitor::run(handle.clone(), monitor_events, ended.clone()));
  forward::start(forwards, forward_events, handle.clone(), ended.clone(), &mut tasks);

  // SFTP 命令通道：UI 丢弃全部句柄后 recv 会立即返回 Err，必须先把这一臂停掉，
  // 否则它会永远就绪、把主循环变成忙等（定时器与其它臂都排不上）
  let mut sftp_open = true;
  let exit = loop {
    tokio::select! {
      biased;
      // shell 侧的终态来源：远端退出、连接断掉、worker 退出
      event = shell_events.recv() => match event {
        Ok(ShellEvent::Exited(status)) => {
          let description = match status {
            Some(status) => format!("远端 Shell 已退出（状态码 {status}）"),
            None => "远端 Shell 已退出".to_owned(),
          };
          break SessionExit { description, reason: ExitReason::ShellExit };
        }
        Ok(ShellEvent::Broken) => break connection_lost(&findings).await,
        Ok(ShellEvent::WorkerGone) => break SessionExit {
          description: "会话已关闭".to_owned(),
          reason: ExitReason::Closed,
        },
        // 事件通道关闭只可能是各任务都已退出：按断连收尾
        Err(_) => break connection_lost(&findings).await,
      },
      command = commands.recv() => match command {
        Ok(PumpCommand::Resize { columns, lines, cell_size }) => {
          let cols = columns.min(u32::MAX as usize) as u32;
          let rows = lines.min(u32::MAX as usize) as u32;
          let pixels = (
            cols.saturating_mul(u32::from(cell_size.0)),
            rows.saturating_mul(u32::from(cell_size.1)),
          );
          // 窗口尺寸变更绝不阻塞主循环：socket 写不动就跳过这一次。对端窗口为 0 时
          // 挂起的写不会自己醒（russh #866），所以与「会话结束」令牌配对。
          let _ = tokio::select! {
            biased;
            _ = ended.cancelled() => None,
            changed = tokio::time::timeout(
              RESIZE_BUDGET,
              write_half.window_change(cols, rows, pixels.0, pixels.1),
            ) => Some(changed),
          };
        }
        Ok(PumpCommand::Close) | Err(_) => break SessionExit {
          description: "会话已关闭".to_owned(),
          reason: ExitReason::Closed,
        },
      },
      command = sftp_commands.recv(), if sftp_open => match command {
        Ok(command) => transfers.handle(command, &sftp).await,
        // UI 侧丢弃了句柄：SFTP 随会话一起结束，但 shell 不因此关闭
        Err(_) => sftp_open = false,
      },
      finished = transfers.tasks.join_next(), if !transfers.tasks.is_empty() => {
        if let Some(Ok(id)) = finished {
          transfers.cancels.remove(&id);
        }
      },
    }
  };

  // 收尾：先取消「会话结束」，让传输任务在宽限内上报终态，再释放其余任务
  zhimaterm_base::event!(
    "zhimaterm_session",
    "ssh.session_finished",
    reason = exit.reason,
    description = &exit.description
  );
  ended.cancel();
  transfers.finish().await;
  // 终态先落进共享状态，再让通道与任务退场：worker 下一次 poll_exit 就能读到
  // 真正的结束原因，而不是先看到输出流 EOF、把伴随现象当成终态
  if let Ok(mut state) = state.lock() {
    state.exit = Some(exit.clone());
  }
  // 告别包：服务端能看到明确的断开原因，而不是读超时。它只是礼貌，不值得为它
  // 无限等——对端黑洞时这行会挂到会话任务自己放弃为止。预算之内送不出去就算了：
  // 会话终态已经写进共享状态，socket 随运行时释放照常关闭。
  let _ = tokio::time::timeout(
    FAREWELL_BUDGET,
    handle.disconnect(Disconnect::ByApplication, &exit.description, ""),
  )
  .await;
  tasks.abort_all();
  transfers.tasks.abort_all();
  // 终态已经写进共享状态，这时才允许 worker 看到输出流 EOF
  drop(incoming_hold);
  exit
}

/// 会话断掉时的终态：keepalive 判死与普通断线要分开说（ADR-013 修订）。
async fn connection_lost(findings: &HandlerFindings) -> SessionExit {
  let cause = findings.await_disconnect(DISCONNECT_NOTE_WAIT).await;
  let description = match cause {
    Some(DisconnectCause::Failed {
      keepalive_timeout: true,
    }) => "连接无响应（keepalive 超时）".to_owned(),
    _ => "SSH 连接已断开".to_owned(),
  };
  SessionExit {
    description,
    reason: ExitReason::ConnectionLost,
  }
}

/// shell 读任务：把远端输出交给 worker，并把通道终态报给主循环。
async fn shell_reader(mut read: ChannelReadHalf, incoming: Sender<Vec<u8>>, events: Sender<ShellEvent>) {
  let mut exit_status = None;
  loop {
    match read.wait().await {
      // 带 PTY 的会话里 stderr 与 stdout 是同一个输出流；扩展数据一并并入
      // （ADR-077 记录的行为差异），不单独再开一条 stderr 通道
      Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
        if data.is_empty() {
          continue;
        }
        let sent = incoming.send(data.to_vec()).await;
        if sent.is_err() {
          let _ = events.send(ShellEvent::WorkerGone).await;
          return;
        }
      }
      Some(ChannelMsg::ExitStatus { exit_status: status }) => exit_status = Some(status),
      // exit-signal 只说明被杀：与无状态码的退出同形
      Some(ChannelMsg::ExitSignal { .. }) => {}
      Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) => {
        let _ = events.send(ShellEvent::Exited(exit_status)).await;
        return;
      }
      // 通道队列关闭而没有 EOF：整条连接没了
      None => {
        let _ = events.send(ShellEvent::Broken).await;
        return;
      }
      _ => {}
    }
  }
}

/// shell 写任务：把 worker 的输入写到远端。所有写都与「会话结束」令牌 `select!`
/// 配对——对端窗口为 0 时挂起的写在通道关闭后不会醒（russh #866），不能只靠它。
async fn shell_writer(
  mut writer: std::pin::Pin<Box<dyn AsyncWrite + Send>>,
  outgoing: Receiver<Vec<u8>>,
  ended: CancellationToken,
  events: Sender<ShellEvent>,
) {
  loop {
    let bytes = tokio::select! {
      biased;
      _ = ended.cancelled() => return,
      bytes = outgoing.recv() => bytes,
    };
    let Ok(bytes) = bytes else {
      let _ = events.send(ShellEvent::WorkerGone).await;
      return;
    };
    let written = tokio::select! {
      biased;
      _ = ended.cancelled() => return,
      written = tokio::io::AsyncWriteExt::write_all(&mut writer, &bytes) => written,
    };
    if written.is_err() {
      let _ = events.send(ShellEvent::Broken).await;
      return;
    }
  }
}

/// SFTP 命令分支的全部可变状态：传输任务表、取消令牌与任务 id 分配器。
///
/// 三者总是一起进出这个分支（登记任务时要同时动三样），收成一个类型后主循环
/// 只需把它和会话级的只读上下文一起递给命令处理。
struct Transfers {
  tasks: JoinSet<TaskId>,
  cancels: HashMap<TaskId, CancellationToken>,
  next_id: TaskId,
  events: sftp_task::Events,
  ended: CancellationToken,
}

impl Transfers {
  fn new(events: sftp_task::Events, ended: CancellationToken) -> Self {
    Self {
      tasks: JoinSet::new(),
      cancels: HashMap::new(),
      next_id: 1,
      events,
      ended,
    }
  }

  /// 处理一条 SFTP 命令：请求-响应型起独立任务（各自 5 秒预算，见 `sftp.rs`），
  /// 任务型登记后交给 pump 运行时上的传输任务。
  async fn handle(&mut self, command: SftpCommand, sftp: &Sftp) {
    match command {
      // 取消是单向通知，不需要子系统
      SftpCommand::Cancel { task } => {
        if let Some(token) = self.cancels.get(&task) {
          token.cancel();
        }
      }
      SftpCommand::StartUpload {
        local,
        remote,
        overwrite,
        reply,
      } => {
        let Some(session) = transfer_session(sftp, &reply).await else {
          return;
        };
        self.register(
          session,
          |id| sftp_task::TransferTask::upload(id, local, remote, overwrite),
          reply,
        );
      }
      SftpCommand::StartDownload {
        remote,
        local,
        overwrite,
        reply,
      } => {
        let Some(session) = transfer_session(sftp, &reply).await else {
          return;
        };
        self.register(
          session,
          |id| sftp_task::TransferTask::download(id, remote, local, overwrite),
          reply,
        );
      }
      // 请求-响应型：子系统不可用与超时都由它按人话回执
      other => sftp.run_command(other).await,
    }
  }

  /// 起一个传输任务并回执任务 id。事件通道已关闭时任务无处报告结果，直接拒绝。
  fn register(
    &mut self,
    session: Arc<SftpSession>,
    build: impl FnOnce(TaskId) -> sftp_task::TransferTask,
    reply: Sender<Result<TaskId, String>>,
  ) {
    if self.events.is_closed() {
      let _ = reply.try_send(Err("SFTP 事件通道已关闭，任务无法报告结果".to_owned()));
      return;
    }
    let id = self.next_id;
    self.next_id += 1;
    let cancel = CancellationToken::new();
    self.cancels.insert(id, cancel.clone());
    let driver_events = self.events.clone();
    let ended = self.ended.clone();
    let task = build(id);
    self.tasks.spawn(async move {
      sftp_task::drive(task, SftpRemoteFs::new(session), driver_events, cancel, ended).await;
      id
    });
    let _ = reply.try_send(Ok(id));
  }

  /// 会话收尾：先取消全部任务，再在宽限内等它们上报终态；超时的随运行时释放。
  async fn finish(&mut self) {
    for token in self.cancels.values() {
      token.cancel();
    }
    let deadline = tokio::time::Instant::now() + TRANSFER_END_GRACE;
    while !self.tasks.is_empty() {
      match tokio::time::timeout_at(deadline, self.tasks.join_next()).await {
        Ok(Some(_)) => {}
        // 超时或已空：剩下的任务随运行时释放
        _ => break,
      }
    }
  }
}

/// 传输任务需要的 SFTP 会话；拿不到时按基线文案回执，调用方不必等。
async fn transfer_session(sftp: &Sftp, reply: &Sender<Result<TaskId, String>>) -> Option<Arc<SftpSession>> {
  match sftp.session().await {
    Ok(session) => Some(session),
    Err(error) => {
      let _ = reply.send(Err(format!("任务无法开始：{error}"))).await;
      None
    }
  }
}

/// 写端：交给 pump 发送。`flush` 是空操作，字节一入队就交给了 pump；
/// 队列满时在这里等待（有界背压，与迁移前同形）。
struct ChannelWriter {
  outgoing: Sender<Vec<u8>>,
}

impl Write for ChannelWriter {
  fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
    self
      .outgoing
      .send_blocking(bytes.to_vec())
      .map_err(|_| std::io::Error::new(ErrorKind::BrokenPipe, "SSH pump 已退出"))?;
    Ok(bytes.len())
  }

  fn flush(&mut self) -> std::io::Result<()> {
    Ok(())
  }
}

/// 读端：把 pump 收下的字节交给 worker 的读线程。
struct ChannelReader {
  incoming: Receiver<Vec<u8>>,
  /// 上次取到但没读完的余量
  pending: Vec<u8>,
}

impl Read for ChannelReader {
  fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
    if self.pending.is_empty() {
      match smol::block_on(self.incoming.recv()) {
        Ok(bytes) => self.pending = bytes,
        // pump 退出即数据流结束
        Err(_) => return Ok(0),
      }
    }

    let count = self.pending.len().min(buffer.len());
    buffer[..count].copy_from_slice(&self.pending[..count]);
    self.pending.drain(..count);
    Ok(count)
  }
}

#[cfg(test)]
mod tests {
  use super::PIPE_CAPACITY;

  /// 有界背压：队列深度是常量契约（requirements §4），改动要走 ADR。
  #[test]
  fn pipe_capacity_is_bounded() {
    assert_eq!(PIPE_CAPACITY, 64);
  }
}
