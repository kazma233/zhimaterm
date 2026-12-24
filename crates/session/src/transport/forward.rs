//! 本地端口转发（ADR-011、ADR-076）：连接建立时按配置把每条 `-L` 规则听在
//! 本地，accept 后的连接经 SSH `direct-tcpip` 开通道并做双向搬运。
//!
//! 远程转发、动态 SOCKS 与运行中增删已随 ADR-076 退役。实现全部是 pump 运行时
//! 上的任务（ADR-077）：每条规则一个 accept 任务，每条连接一个中继任务；
//! 单条规则失败只上报 `ListenFailed`，不中止会话。

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use russh::client;
use smol::channel::{Receiver, Sender};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::ssh::{SessionHandler, within_budget};
use crate::{ForwardEvent, ForwardId, ForwardRule};

/// 转发状态事件通道深度：状态是瞬态展示数据，满了丢弃等下一次变化。
const FORWARD_EVENT_CAPACITY: usize = 32;
/// 打开转发通道的预算：russh 的 `channel_open_direct_tcpip` 没有内置超时（#329），
/// 远端不回就不会结束，必须外面上限，否则一条连接的 accept 任务会永久挂住。
const FORWARD_OPEN_BUDGET: Duration = Duration::from_secs(5);

/// 建立全部本地转发并在 pump 的运行时上起任务。规则在连接建立时固定，运行中不增删；
/// 每条规则的结果都以事件上报，失败不中止其余。
pub(super) fn start(
  rules: Vec<ForwardRule>,
  events: Sender<ForwardEvent>,
  handle: Arc<client::Handle<SessionHandler>>,
  ended: CancellationToken,
  tasks: &mut JoinSet<()>,
) {
  for rule in rules {
    let listener = match bind_listener(&rule.bind_addr, rule.bind_port) {
      Ok(listener) => listener,
      Err(error) => {
        report(
          &events,
          ForwardEvent::ListenFailed {
            rule: rule.id,
            reason: format!("{}:{} 监听失败：{error}", rule.bind_addr, rule.bind_port),
          },
        );
        continue;
      }
    };
    // 请求端口 0 时由系统分配，实际端口以绑定结果为准
    let port = listener
      .local_addr()
      .map(|address| address.port())
      .unwrap_or(rule.bind_port);
    // 先交给 tokio 再报「已监听」：接管失败也算监听失败，不能先报成功再报失败
    let listener = match tokio::net::TcpListener::from_std(listener) {
      Ok(listener) => listener,
      Err(error) => {
        report(
          &events,
          ForwardEvent::ListenFailed {
            rule: rule.id,
            reason: format!("{}:{} 监听失败：{error}", rule.bind_addr, rule.bind_port),
          },
        );
        continue;
      }
    };
    report(&events, ForwardEvent::Listening { rule: rule.id, port });
    tasks.spawn(accept_loop(
      rule,
      listener,
      events.clone(),
      handle.clone(),
      ended.clone(),
    ));
  }
}

/// 一条规则的 accept 任务：接到连接就起一个中继任务，会话结束时整组退出。
async fn accept_loop(
  rule: ForwardRule,
  listener: tokio::net::TcpListener,
  events: Sender<ForwardEvent>,
  handle: Arc<client::Handle<SessionHandler>>,
  ended: CancellationToken,
) {
  let active = Arc::new(AtomicUsize::new(0));
  // 本规则的中继任务归本任务回收：会话结束时随它一起丢弃
  let mut relays: JoinSet<()> = JoinSet::new();
  loop {
    tokio::select! {
      biased;
      _ = ended.cancelled() => return,
      // 回收已结束的中继，避免任务表无限增长
      Some(_) = relays.join_next(), if !relays.is_empty() => {}
      accepted = listener.accept() => {
        match accepted {
          Ok((stream, _)) => {
            relays.spawn(relay(
              rule.clone(),
              stream,
              handle.clone(),
              events.clone(),
              active.clone(),
              ended.clone(),
            ));
          }
          // 监听 socket 本身失效（本地网络栈错误）：上报后放弃这条规则
          Err(_) => {
            report(&events, ForwardEvent::Closed { rule: rule.id });
            return;
          }
        }
      }
    }
  }
}

/// 一条转发连接：开远端通道，双向搬运直到两侧都结束。
async fn relay(
  rule: ForwardRule,
  stream: tokio::net::TcpStream,
  handle: Arc<client::Handle<SessionHandler>>,
  events: Sender<ForwardEvent>,
  active: Arc<AtomicUsize>,
  ended: CancellationToken,
) {
  let opened = tokio::select! {
    biased;
    _ = ended.cancelled() => return,
    opened = within_budget(
      FORWARD_OPEN_BUDGET,
      "打开转发通道",
      handle.channel_open_direct_tcpip(&rule.target_host, u32::from(rule.target_port), "127.0.0.1", 0),
    ) => opened,
  };
  let channel = match opened {
    Ok(channel) => channel,
    Err(error) => {
      // 单条连接的失败只记录，不影响规则与会话（ADR-011）
      zhimaterm_base::event!(
        "zhimaterm_session",
        "forward.open_failed",
        rule = rule.id,
        error = format!("{error:#}")
      );
      return;
    }
  };

  let count = active.fetch_add(1, Ordering::Relaxed) + 1;
  report(
    &events,
    ForwardEvent::ConnCount {
      rule: rule.id,
      active: count,
    },
  );
  let mut channel: russh::ChannelStream<russh::client::Msg> = channel.into_stream();
  let mut stream = stream;
  tokio::select! {
    biased;
    _ = ended.cancelled() => {}
    // 半关闭由 copy_bidirectional 传递：一侧 EOF 后关掉另一侧的写方向
    _ = tokio::io::copy_bidirectional(&mut channel, &mut stream) => {}
  }
  let count = active.fetch_sub(1, Ordering::Relaxed) - 1;
  report(
    &events,
    ForwardEvent::ConnCount {
      rule: rule.id,
      active: count,
    },
  );
}

/// 转发事件外发：通道满或 UI 已关闭时丢弃，不值得为它背压 pump。
/// 漏斗一行 debug 记下种类与规则 id，消息原文（含监听地址等）属于 UI（ADR-075 修订段）。
fn report(events: &Sender<ForwardEvent>, event: ForwardEvent) {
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
  let _ = events.try_send(event);
}

/// 建监听 socket：Unix 在 bind 前设 SO_REUSEADDR；Windows 不设（避免端口
/// 劫持），保留默认独占语义，端口冲突由 ListenFailed 如实上报。
fn bind_listener(bind_addr: &str, bind_port: u16) -> std::io::Result<TcpListener> {
  #[cfg(unix)]
  {
    use std::net::ToSocketAddrs;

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
    Err(
      last_error.unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::AddrNotAvailable, "监听地址没有可用的地址")),
    )
  }
  #[cfg(not(unix))]
  {
    // 非阻塞：tokio 的监听 socket 不接受阻塞句柄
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
  /// 监听 socket 必须是非阻塞的（tokio 的监听 socket 从它接管），端口 0 由系统分配。
  #[test]
  fn listener_is_nonblocking_and_gets_a_real_port() {
    let listener = super::bind_listener("127.0.0.1", 0).expect("回环应能监听");
    assert_ne!(listener.local_addr().unwrap().port(), 0);
    assert_eq!(
      listener.accept().unwrap_err().kind(),
      std::io::ErrorKind::WouldBlock,
      "空队列上 accept 应立即返回，不能阻塞"
    );
  }

  #[cfg(unix)]
  #[test]
  fn listener_rebinds_while_old_connections_are_in_time_wait() {
    use std::net::TcpStream;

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
