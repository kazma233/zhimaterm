//! 本地端口转发（ADR-011、ADR-076）：连接建立时按配置把每条 `-L` 规则听在
//! 本地，accept 后的连接经 SSH `direct-tcpip` 开通道并做双向搬运。
//!
//! 远程转发、动态 SOCKS 与运行中增删已随 ADR-076 退役。所有 ssh2 调用仍在
//! pump 线程串行（ADR-001）；监听 socket 为非阻塞，fd 进等待集合，accept 由
//! pump 每轮执行。单条规则失败只上报 `ListenFailed`，不中止会话。

use smol::channel::{Receiver, Sender};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};

use super::poll::{Events, PollFd, RawSock, as_raw_listener, as_raw_sock};
use super::ssh::retry_brief;
use crate::{ForwardEvent, ForwardId, ForwardRule};

/// 单次读缓冲：一轮内一条连接最多搬这么多新数据。
const IO_CHUNK: usize = 8 * 1024;
/// 转发状态事件通道深度：状态是瞬态展示数据，满了丢弃等下一次变化。
const FORWARD_EVENT_CAPACITY: usize = 32;

/// pump 持有的本地转发集合。规则在连接建立时固定，运行中不增删。
pub(super) struct ForwardSet {
  /// 本地监听（非阻塞，accept 由 pump 执行）
  locals: Vec<LocalForward>,
  /// 活跃桥接
  conns: Vec<ForwardConn>,
  /// 每条规则的活跃连接数；变化时发事件
  counts: Vec<(ForwardId, usize)>,
  events: Sender<ForwardEvent>,
}

struct LocalForward {
  id: ForwardId,
  target_host: String,
  target_port: u16,
  listener: TcpListener,
}

struct ForwardConn {
  rule: ForwardId,
  channel: ssh2::Channel,
  stream: TcpStream,
  /// 从 stream 读到、待写 channel
  to_remote: Vec<u8>,
  /// 从 channel 读到、待写 stream
  to_local: Vec<u8>,
  stream_eof: bool,
  channel_eof: bool,
}

impl ForwardSet {
  /// 建立全部本地转发（在 pump 线程开头调用）。每条规则的结果都以事件上报，
  /// 失败不中止其余。
  pub(super) fn establish(
    rules: Vec<ForwardRule>,
    events: Sender<ForwardEvent>,
    _session: &ssh2::Session,
    _socket: RawSock,
  ) -> Self {
    let mut set = Self {
      locals: Vec::new(),
      conns: Vec::new(),
      counts: Vec::new(),
      events,
    };
    for rule in rules {
      set.counts.push((rule.id, 0));
      match bind_listener(&rule.bind_addr, rule.bind_port) {
        Ok(listener) => {
          // 请求端口 0 时由系统分配，实际端口以绑定结果为准
          let actual = listener
            .local_addr()
            .map(|address| address.port())
            .unwrap_or(rule.bind_port);
          set.report(ForwardEvent::Listening {
            rule: rule.id,
            port: actual,
          });
          set.locals.push(LocalForward {
            id: rule.id,
            target_host: rule.target_host,
            target_port: rule.target_port,
            listener,
          });
        }
        Err(error) => set.report(ForwardEvent::ListenFailed {
          rule: rule.id,
          reason: format!("{}:{} 监听失败：{error}", rule.bind_addr, rule.bind_port),
        }),
      }
    }
    set
  }

  fn report(&self, event: ForwardEvent) {
    // 状态是瞬态展示数据：通道满或 UI 已关闭时丢弃，不值得为它背压 pump。
    // 漏斗一行 debug：转发事件何时发生、哪条规则，只看日志可回放时序；
    // 消息原文（含监听地址等）属于 UI，不进诊断日志（ADR-075 修订段）
    let (kind, rule, port) = forward_event_kind(&event);
    match (rule, port) {
      (Some(rule), Some(port)) => {
        zhimaterm_base::event!("zhimaterm_session", "forward.report", kind, rule, port);
      }
      (Some(rule), None) => {
        zhimaterm_base::event!("zhimaterm_session", "forward.report", kind, rule);
      }
      _ => {
        zhimaterm_base::event!("zhimaterm_session", "forward.report", kind);
      }
    }
    let _ = self.events.try_send(event);
  }

  /// 是否有转发工作要做：没有本地监听也没有活跃连接才算闲。
  pub(super) fn is_idle(&self) -> bool {
    self.locals.is_empty() && self.conns.is_empty()
  }

  /// 每轮推进：accept 本地监听、逐条搬运、回收结束的连接并上报计数。
  pub(super) fn pump_round(&mut self, session: &ssh2::Session, socket: RawSock) {
    let mut broken = Vec::new();
    for (position, local) in self.locals.iter_mut().enumerate() {
      loop {
        match local.listener.accept() {
          Ok((stream, _)) => {
            let id = local.id;
            let target = (local.target_host.clone(), local.target_port);
            let _ = stream.set_nonblocking(true);
            if let Ok(channel) = retry_brief(session, socket, "打开转发通道", || {
              session.channel_direct_tcpip(&target.0, target.1, None)
            }) {
              self.conns.push(ForwardConn::new(id, channel, stream));
            }
          }
          Err(error) if error.kind() == ErrorKind::WouldBlock => break,
          Err(_) => {
            broken.push((position, local.id));
            break;
          }
        }
      }
    }
    for (position, id) in broken.into_iter().rev() {
      self.locals.remove(position);
      self.report(ForwardEvent::Closed { rule: id });
    }

    self.step_conns();
  }

  /// 逐条搬运并回收结束的连接；连接数变化时上报。
  fn step_conns(&mut self) {
    let mut closed = Vec::new();
    for (position, conn) in self.conns.iter_mut().enumerate() {
      if !conn.step() {
        closed.push(position);
      }
    }
    for position in closed.into_iter().rev() {
      let mut conn = self.conns.remove(position);
      // 通道显式关闭（发 EOF + close），stream 随 drop 断开
      let _ = conn.channel.close();
    }

    let mut next: Vec<(ForwardId, usize)> = self.counts.iter().map(|(id, _)| (*id, 0)).collect();
    for conn in &self.conns {
      if let Some(entry) = next.iter_mut().find(|(id, _)| *id == conn.rule) {
        entry.1 += 1;
      }
    }
    let mut changed = Vec::new();
    for ((id, was), (_, now)) in self.counts.iter_mut().zip(&next) {
      if *was != *now {
        *was = *now;
        changed.push((*id, *now));
      }
    }
    for (rule, active) in changed {
      self.report(ForwardEvent::ConnCount { rule, active });
    }
  }

  /// 全部本地监听与活跃连接的 socket → 等待集合。channel 侧不进集合：它的
  /// 数据经由会话 socket 到达，pump 每轮无条件读（与监控通道同模式）。
  pub(super) fn poll_fds(&self) -> Vec<PollFd> {
    let mut fds: Vec<PollFd> = self
      .locals
      .iter()
      .map(|local| PollFd::new(as_raw_listener(&local.listener), Events::READ))
      .collect();
    fds.extend(self.conns.iter().map(|conn| {
      let mut events = Events::READ;
      if !conn.to_local.is_empty() {
        events |= Events::WRITE;
      }
      PollFd::new(as_raw_sock(&conn.stream), events)
    }));
    fds
  }
}

impl ForwardConn {
  fn new(rule: ForwardId, channel: ssh2::Channel, stream: TcpStream) -> Self {
    // 桥接的两侧都按非阻塞驱动：读空/写满立即让出，就绪性交给 pump 的等待集合
    let _ = stream.set_nonblocking(true);
    Self {
      rule,
      channel,
      stream,
      to_remote: Vec::new(),
      to_local: Vec::new(),
      stream_eof: false,
      channel_eof: false,
    }
  }

  /// 一轮有限量搬运。返回连接是否仍存活：双向 EOF 且缓冲排空才算完成。
  fn step(&mut self) -> bool {
    let mut buffer = [0u8; IO_CHUNK];

    // 通道 → 本地
    if !self.channel_eof {
      match Read::read(&mut self.channel, &mut buffer) {
        Ok(0) => self.channel_eof = true,
        Ok(read) => self.to_local.extend_from_slice(&buffer[..read]),
        Err(error) if error.kind() == ErrorKind::WouldBlock => {}
        Err(_) => return false,
      }
    }
    // 本地 → 通道
    if !self.stream_eof {
      match self.stream.read(&mut buffer) {
        Ok(0) => self.stream_eof = true,
        Ok(read) => self.to_remote.extend_from_slice(&buffer[..read]),
        Err(error) if error.kind() == ErrorKind::WouldBlock => {}
        Err(_) => return false,
      }
    }

    // 排空待发；非阻塞写下写不动就留给下一轮
    while !self.to_remote.is_empty() {
      match Write::write(&mut self.channel, &self.to_remote) {
        Ok(written) => {
          self.to_remote.drain(..written);
        }
        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
        Err(_) => return false,
      }
    }
    while !self.to_local.is_empty() {
      match self.stream.write(&self.to_local) {
        Ok(written) => {
          self.to_local.drain(..written);
        }
        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
        Err(_) => return false,
      }
    }

    // 半关闭：一侧 EOF 且它的待发排空后，把 EOF 传递给另一侧
    if self.stream_eof && self.to_remote.is_empty() {
      let _ = self.channel.send_eof();
    }
    if self.channel_eof && self.to_local.is_empty() {
      let _ = self.stream.shutdown(Shutdown::Write);
    }

    !(self.channel_eof && self.stream_eof && self.to_local.is_empty() && self.to_remote.is_empty())
  }
}

/// 建监听 socket：Unix 在 bind 前设 SO_REUSEADDR；Windows 不设（避免端口
/// 劫持），保留默认独占语义，端口冲突由 ListenFailed 如实上报。
fn bind_listener(bind_addr: &str, bind_port: u16) -> std::io::Result<TcpListener> {
  #[cfg(unix)]
  {
    use socket2::{Domain, Protocol, Socket, Type};

    let mut last_error = None;
    for address in (bind_addr, bind_port).to_socket_addrs()? {
      let domain = if address.is_ipv6() { Domain::IPV6 } else { Domain::IPV4 };
      let socket = match Socket::new(domain, Type::STREAM, Some(Protocol::TCP)) {
        Ok(socket) => socket,
        Err(error) => {
          last_error = Some(error);
          continue;
        }
      };
      let setup = socket
        .set_reuse_address(true)
        .and_then(|_| socket.set_nonblocking(true))
        .and_then(|_| socket.bind(&address.into()))
        .and_then(|_| socket.listen(128));
      match setup {
        Ok(()) => return Ok(socket.into()),
        Err(error) => last_error = Some(error),
      }
    }
    Err(last_error.unwrap_or_else(|| std::io::Error::new(ErrorKind::AddrNotAvailable, "监听地址没有可用的地址")))
  }
  #[cfg(not(unix))]
  {
    // 非阻塞 accept：fd 进等待集合
    let listener = TcpListener::bind((bind_addr, bind_port))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
  }
}

/// 建转发事件流（容量见 FORWARD_EVENT_CAPACITY），pump 与 UI 各持一端。
pub(super) fn forward_events_channel() -> (Sender<ForwardEvent>, Receiver<ForwardEvent>) {
  smol::channel::bounded(FORWARD_EVENT_CAPACITY)
}

/// 转发事件在日志里的归类：种类固定枚举名，规则 id 与实际端口只有对应
/// 变体才有。
fn forward_event_kind(event: &ForwardEvent) -> (&'static str, Option<ForwardId>, Option<u16>) {
  match event {
    ForwardEvent::Listening { rule, port } => ("listening", Some(*rule), Some(*port)),
    ForwardEvent::ListenFailed { rule, .. } => ("listen_failed", Some(*rule), None),
    ForwardEvent::Closed { rule } => ("closed", Some(*rule), None),
    ForwardEvent::ConnCount { rule, .. } => ("conn_count", Some(*rule), None),
  }
}

#[cfg(test)]
mod tests {
  use std::net::TcpStream;

  /// 监听 socket 必须是非阻塞的（pump 每轮自己 accept），端口 0 由系统分配。
  #[test]
  fn listener_is_nonblocking_and_gets_a_real_port() {
    let listener = super::bind_listener("127.0.0.1", 0).expect("回环应能监听");
    assert_ne!(listener.local_addr().unwrap().port(), 0);
    assert_eq!(
      listener.accept().unwrap_err().kind(),
      std::io::ErrorKind::WouldBlock,
      "空队列上 accept 应立即返回，不能阻塞 pump"
    );
  }

  #[cfg(unix)]
  #[test]
  fn listener_rebinds_while_old_connections_are_in_time_wait() {
    let listener = super::bind_listener("127.0.0.1", 0).expect("回环应能监听");
    let port = listener.local_addr().unwrap().port();
    let client = TcpStream::connect(("127.0.0.1", port)).expect("应能连上");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let server = loop {
      match listener.accept() {
        Ok((server, _)) => break server,
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
          std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Err(error) => panic!("应收到连接：{error}"),
      }
    };
    drop(server);
    drop(listener);
    drop(client);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
      match super::bind_listener("127.0.0.1", port) {
        Ok(_) => break,
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse && std::time::Instant::now() < deadline => {
          std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err(error) => panic!("TIME_WAIT 不应阻止同一端口重新监听：{error}"),
      }
    }
  }
}
