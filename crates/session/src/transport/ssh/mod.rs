//! SSH 传输：pump 线程独占 russh 会话，照看 shell 通道、SFTP 子系统、远端监控与
//! 本地转发（ADR-004/077）。
//!
//! 每个会话一条线程，线程内是一个 tokio current-thread 运行时：russh 会话、通道与
//! 全部传输任务只在它上面被驱动。**运行时的创建、连接期与运行期都在同一条线程上**——
//! 运行时跨线程搬移会让它的 IO / 定时器驱动留在旧线程，会话从此再也收不到数据
//! （写出正常、读入永久挂起），这是实测过的坑，不要再把连接期搬回 worker 线程。
//!
//! 连接期需要用户确认主机密钥时，pump 线程经通道把请求交给 worker（`ConnectAsks`），
//! worker 答复后 pump 继续；worker 在这段等待里照常消化会话命令。
//!
//! 生命周期按 ADR-005：远端 shell 通道结束即结束整个会话（SFTP 一并关闭）；会话也随
//! 用户关闭、socket 断开或 keepalive 判死而结束。
//!
//! 目录分界（ADR-004 修订）：本文件是 open 编排与跨文件共享的连接原语——连接预算、
//! connect_tcp、within；认证与主机信任在 `auth`，SFTP 在 `sftp`，pump 与传输任务在
//! `pump`。

mod auth;
mod pump;
mod sftp;

use std::future::Future;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use russh::{Channel, ChannelMsg, client};
use smol::channel::{Receiver, Sender};

use super::ConnectAsks;
use super::Transport;
use crate::SshTarget;
use auth::{HandlerFindings, HostCheck, HostTrust};
// 主机回调类型：`forward` / `monitor` / `sftp` 都把它挂在句柄类型上
pub(in crate::transport) use auth::SessionHandler;

/// 连接期的产物：会话句柄、已启动的 shell 通道与回调留下的旁路结论。
/// 整组交给 pump 的主循环，此后只在它上面被驱动。
pub(super) struct Established {
  pub handle: std::sync::Arc<client::Handle<SessionHandler>>,
  pub shell: Channel<client::Msg>,
  pub findings: HandlerFindings,
}

/// 连接的整体预算（ADR-013/073/076）：TCP + 握手 + 认证 + 开通道 + PTY + shell
/// 共用一份截止时间；两段式主机信任等待用户确认的时间从预算里扣除
/// （`pause`/`resume`），用户思考多久都不算连接超时。
pub(super) struct ConnectBudget {
  deadline: Instant,
  paused_at: Option<Instant>,
}

impl ConnectBudget {
  pub(super) fn new(timeout: Duration) -> Self {
    Self {
      deadline: Instant::now() + timeout,
      paused_at: None,
    }
  }

  pub(super) fn deadline(&self) -> Instant {
    self.deadline
  }

  /// 开始等待用户输入：暂停计时。重复调用只记第一次。
  pub(super) fn pause(&mut self) {
    if self.paused_at.is_none() {
      self.paused_at = Some(Instant::now());
    }
  }

  /// 用户输入结束：把暂停时长补回截止时间。
  pub(super) fn resume(&mut self) {
    if let Some(at) = self.paused_at.take() {
      self.deadline += at.elapsed();
    }
  }
}

/// 认证方式查询的独立短上限：它只是"查不到就都试"的优化，慢服务器
/// （惩罚策略挂起请求）不值得为它耗掉预算。
const AUTH_METHODS_TIMEOUT: Duration = Duration::from_secs(5);
/// 单个地址的 TCP 连接超时上限（连接级预算之内：多地址逐一尝试，各自计时）。
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// 主机密钥的确认请求：ADR-002 要求显示算法与 SHA-256 指纹。
/// `changed` 区分首次信任与「已记录主机的密钥变化」——后者是更强的警示。
#[derive(Clone, Debug)]
pub struct TrustRequest {
  pub host: String,
  pub port: u16,
  pub algorithm: String,
  pub fingerprint: String,
  pub changed: bool,
}

/// pump 线程 → worker 的连接期消息。
pub(super) enum ConnectEvent {
  /// 未知/变化的主机密钥：worker 把请求交给 UI，再把答案送回。
  Trust(TrustRequest),
  /// 连接就绪，传输层交给 worker。
  Ready(Box<Transport>),
  /// 连接失败（含用户拒绝信任）。
  Failed(anyhow::Error),
}

/// 一次连接尝试的结果：会话就绪，或被主机信任校验拦下。
enum Handshake {
  Ready(Established),
  Trust(HostTrust),
}

/// 打开一个 SSH 会话：pump 线程负责运行时、连接期与运行期，worker 只在这段等待里
/// 代答主机密钥确认，然后把传输层拿走。
pub(super) fn open(
  target: &SshTarget,
  columns: usize,
  lines: usize,
  number: usize,
  asks: &mut dyn ConnectAsks,
) -> Result<Transport> {
  let (events_tx, events_rx) = smol::channel::bounded(2);
  let (answers_tx, answers_rx) = smol::channel::bounded(1);
  // pump 线程退出时发一次，收尾（Control::shutdown）据此确认运行时已释放
  let (finished_tx, finished_rx) = smol::channel::bounded(1);
  pump::spawn(
    target.clone(),
    columns,
    lines,
    number,
    events_tx,
    answers_rx,
    finished_tx,
    finished_rx,
  )?;

  loop {
    match smol::block_on(events_rx.recv()) {
      Ok(ConnectEvent::Trust(request)) => {
        let accepted = asks.trust(request)?;
        // 用户答复期间会话可能已被关闭：送不进去就等于取消，pump 侧按断连收尾
        let _ = answers_tx.send_blocking(accepted);
      }
      Ok(ConnectEvent::Ready(transport)) => return Ok(*transport),
      Ok(ConnectEvent::Failed(error)) => return Err(error),
      Err(_) => bail!("SSH pump 线程提前退出"),
    }
  }
}

/// 连接编排（pump 线程）：TCP → 握手（主机信任回调在此判定）→ 认证 → 开 shell。
/// 未知/变化的密钥先关连接、把请求交给 worker 等答复，再记录/替换并重连。
///
/// 阶段边界用事件打点，不在这里挂跨 `.await` 的 span：ADR-075 规定 span 守卫
/// 不得跨挂起点持有，而这几个阶段内部都有 await（等用户答复的时长还不可控）。
async fn connect_loop(
  target: &SshTarget,
  columns: usize,
  lines: usize,
  budget: &mut ConnectBudget,
  events: &Sender<ConnectEvent>,
  answers: &Receiver<bool>,
) -> Result<Established> {
  loop {
    zhimaterm_base::event!("zhimaterm_session", "ssh.open_attempt");
    let tcp = connect_tcp(&target.host, target.port, budget.deadline())?;
    // russh 只接 tokio 的 TcpStream，它要求底层 socket 已是非阻塞
    tcp.set_nonblocking(true).context("设置 SSH socket 为非阻塞失败")?;
    // 关 Nagle 与 OpenSSH 一致（交互式小包不等聚合）；设不上只是退化，不阻断连接
    let _ = tcp.set_nodelay(true);

    match establish(tcp, target, columns, lines, budget.deadline()).await {
      Ok(Handshake::Ready(established)) => return Ok(established),
      Ok(Handshake::Trust(trust)) => {
        zhimaterm_base::event!("zhimaterm_session", "ssh.open_awaiting_trust");
        budget.pause();
        let accepted = ask_trust(events, answers, trust.request.clone()).await?;
        budget.resume();
        auth::host_trust::apply_host_trust(target, &trust, accepted)?;
      }
      Err(error) => return Err(error),
    }
  }
}

/// 把主机密钥确认交给 worker 并等答复。worker 侧关闭（会话被丢弃）按取消处理。
async fn ask_trust(events: &Sender<ConnectEvent>, answers: &Receiver<bool>, request: TrustRequest) -> Result<bool> {
  events
    .send(ConnectEvent::Trust(request))
    .await
    .map_err(|_| anyhow::anyhow!("会话已关闭"))?;
  answers.recv().await.map_err(|_| anyhow::anyhow!("会话已关闭"))
}

/// 握手、主机信任、认证与开 shell，全程受 `deadline` 约束。
async fn establish(
  tcp: TcpStream,
  target: &SshTarget,
  columns: usize,
  lines: usize,
  deadline: Instant,
) -> Result<Handshake> {
  let handler = SessionHandler::new(&target.host, target.port);
  let findings = handler.findings();
  let config = auth::client_config(&target.behavior);
  let stream = tokio::net::TcpStream::from_std(tcp).context("接管 SSH socket 失败")?;
  let handshake = within(deadline, "SSH 握手", client::connect_stream(config, stream, handler)).await;
  let mut handle = match handshake {
    Ok(handle) => handle,
    Err(error) => {
      // 主机信任校验没过时 russh 只报 UnknownKey：真正的原因在回调留下的带外记录里
      return match findings.take_host_check() {
        Some(HostCheck::Trust(trust)) => Ok(Handshake::Trust(*trust)),
        Some(HostCheck::Unreadable(error)) => Err(error),
        None => Err(error),
      };
    }
  };
  zhimaterm_base::event!("zhimaterm_session", "ssh.handshake_done");

  auth::login::authenticate(&mut handle, target, deadline).await?;
  let shell = open_shell(&mut handle, target, columns, lines, deadline).await?;
  zhimaterm_base::event!("zhimaterm_session", "ssh.shell_started");

  Ok(Handshake::Ready(Established {
    handle: std::sync::Arc::new(handle),
    shell,
    findings,
  }))
}

/// 开会话通道并启动 shell：pty → env → shell，与 OpenSSH 的顺序一致。pty 与 shell
/// 要回执；russh 的 `request_*` 只负责发送，回执经通道消息到达。
async fn open_shell(
  handle: &mut client::Handle<SessionHandler>,
  target: &SshTarget,
  columns: usize,
  lines: usize,
  deadline: Instant,
) -> Result<Channel<client::Msg>> {
  let mut channel = within(deadline, "打开 SSH 通道", handle.channel_open_session()).await?;
  zhimaterm_base::event!("zhimaterm_session", "ssh.channel_open");
  let cols = columns.min(u32::MAX as usize) as u32;
  let rows = lines.min(u32::MAX as usize) as u32;
  let term = target.behavior.term.as_str();
  let pty_accepted = within(deadline, "申请远端 PTY", async {
    channel.request_pty(true, term, cols, rows, 0, 0, &[]).await?;
    await_shell_reply(&mut channel).await
  })
  .await?;
  if !pty_accepted {
    bail!("远端拒绝 PTY 申请");
  }
  zhimaterm_base::event!("zhimaterm_session", "ssh.pty_ready");

  // 客户端 locale（ADR-019 修订）与真彩声明（ADR-032）：env 请求必须先于 shell
  // （pty → env → shell，与 OpenSSH 顺序一致）。都是尽力而为——不等回执，服务端未配
  // AcceptEnv 会拒绝，不阻断连接，也不上报结果（ADR-076）。
  if let Some(lang) = client_lang() {
    let _ = channel.set_env(false, "LANG", lang).await;
  }
  let _ = channel.set_env(false, "COLORTERM", "truecolor").await;

  let shell_started = within(deadline, "启动远端 Shell", async {
    channel.request_shell(true).await?;
    await_shell_reply(&mut channel).await
  })
  .await?;
  if !shell_started {
    bail!("远端拒绝启动 Shell");
  }
  Ok(channel)
}

/// 等通道请求的回执：pty、shell、subsystem、exec 都是这一形状（russh 把 Success /
/// Failure 送进该通道的消息队列，其余是窗口调整之类的旁路消息）。三处调用点的差别
/// 只有「Eof 算不算确认前就没了」，用参数表达，语义不再各写一份。
///
/// 返回 None = 通道在回执前关闭（Close 或队列关闭）。
pub(in crate::transport) async fn await_channel_reply(
  channel: &mut Channel<client::Msg>,
  eof_closes: bool,
) -> Option<ChannelReply> {
  loop {
    match channel.wait().await {
      Some(ChannelMsg::Success) => return Some(ChannelReply::Accepted),
      Some(ChannelMsg::Failure) => return Some(ChannelReply::Rejected),
      Some(ChannelMsg::Eof) if eof_closes => return None,
      Some(ChannelMsg::Close) | None => return None,
      // pty / shell 的回执可能晚于 Eof 到达，其余旁路消息一律跳过
      Some(_) => {}
    }
  }
}

/// 通道请求的回执结论。
pub(in crate::transport) enum ChannelReply {
  Accepted,
  Rejected,
}

/// 等 shell 类通道请求的回执：拒绝是正常结论（调用方给文案），通道没了是按断连。
async fn await_shell_reply(channel: &mut Channel<client::Msg>) -> Result<bool, russh::Error> {
  match await_channel_reply(channel, false).await {
    Some(ChannelReply::Accepted) => Ok(true),
    Some(ChannelReply::Rejected) => Ok(false),
    // 通道在回执之前就被关掉：按断连处理
    None => Err(russh::Error::Disconnect),
  }
}

/// 在截止时间前等一个远端操作：超时与传输错误都带上操作名报出，错误链保留底层
/// 错误类型供归因。
pub(super) async fn within<T, E>(
  deadline: Instant,
  operation: &str,
  future: impl Future<Output = Result<T, E>>,
) -> Result<T>
where
  E: std::error::Error + Send + Sync + 'static,
{
  let remaining = deadline.saturating_duration_since(Instant::now());
  match tokio::time::timeout(remaining, future).await {
    Ok(Ok(value)) => Ok(value),
    Ok(Err(error)) => Err(anyhow::Error::new(error).context(operation.to_owned())),
    Err(_) => bail!("{operation} 超时"),
  }
}

/// 按时长计预算的 `within`：子模块只知道「给多久」，截止时间由此处换算。
pub(in crate::transport) async fn within_budget<T, E>(
  budget: Duration,
  operation: &str,
  future: impl Future<Output = Result<T, E>>,
) -> Result<T>
where
  E: std::error::Error + Send + Sync + 'static,
{
  within(Instant::now() + budget, operation, future).await
}

/// 客户端 locale 的 LANG 值（ADR-019）：进程 env 优先；macOS GUI 启动没有
/// LANG，用系统 AppleLocale 补 `.UTF-8`（Terminal.app 同法）。推不出返回
/// None——不发 env，维持服务器默认，与 OpenSSH「有什么发什么」一致。
/// 进程内缓存一次。
fn client_lang() -> Option<String> {
  static LANG: OnceLock<Option<String>> = OnceLock::new();
  LANG
    .get_or_init(|| {
      if let Ok(lang) = std::env::var("LANG") {
        let lang = lang.trim().to_owned();
        if !lang.is_empty() {
          return Some(lang);
        }
      }
      apple_locale().map(|tag| apple_locale_to_lang(&tag))
    })
    .clone()
}

/// AppleLocale → LANG：剥 `@` 修饰（如 `en_US@rg=...`），无编码后缀补 `.UTF-8`。
fn apple_locale_to_lang(locale: &str) -> String {
  let base = locale.split('@').next().unwrap_or_default();
  if base.contains('.') {
    base.to_owned()
  } else {
    format!("{base}.UTF-8")
  }
}

#[cfg(target_os = "macos")]
fn apple_locale() -> Option<String> {
  std::process::Command::new("defaults")
    .args(["read", "-g", "AppleLocale"])
    .output()
    .ok()
    .filter(|output| output.status.success())
    .and_then(|output| String::from_utf8(output.stdout).ok())
    .map(|tag| tag.trim().to_owned())
    .filter(|tag| !tag.is_empty())
}

#[cfg(not(target_os = "macos"))]
fn apple_locale() -> Option<String> {
  None
}

pub(super) fn connect_tcp(host: &str, port: u16, deadline: Instant) -> Result<TcpStream> {
  // 主机名、端口与用户名都可以进错误链与日志（ADR-075 修订段口径）：连接
  // 失败要说得清连的是谁、以谁的身份；私钥路径仍不出现
  let _tcp = zhimaterm_base::span!("zhimaterm_session", "tcp");
  let addresses = (host, port)
    .to_socket_addrs()
    .with_context(|| format!("解析主机 {host} 失败"))?;

  let mut attempts = 0u32;
  let mut last_error = None;
  for address in addresses {
    attempts += 1;
    // 每个地址都受同一份连接预算约束：预算不够立即明确失败，不逐个等 20 秒
    let remaining = deadline.saturating_duration_since(Instant::now());
    let timeout = remaining.min(TCP_CONNECT_TIMEOUT);
    if timeout.is_zero() {
      bail!("连接 {host}:{port} 超时");
    }
    match TcpStream::connect_timeout(&address, timeout) {
      Ok(stream) => {
        zhimaterm_base::event!("zhimaterm_session", "ssh.tcp_connected", attempts);
        return Ok(stream);
      }
      Err(error) => {
        zhimaterm_base::event!(
          "zhimaterm_session",
          "ssh.tcp_attempt_rejected",
          attempt = attempts,
          error = &error.to_string()
        );
        last_error = Some(error);
      }
    }
  }

  match last_error {
    Some(error) => Err(error).with_context(|| format!("连接 {host}:{port} 失败")),
    None => bail!("主机 {host} 没有可用的地址"),
  }
}

#[cfg(test)]
mod tests {
  use std::time::{Duration, Instant};

  use super::{ConnectBudget, apple_locale_to_lang};

  /// AppleLocale → LANG 规范化（ADR-019）：剥 `@` 修饰，无编码后缀补 `.UTF-8`。
  #[test]
  fn apple_locale_normalizes_to_a_lang_value() {
    assert_eq!(apple_locale_to_lang("zh_CN"), "zh_CN.UTF-8");
    assert_eq!(apple_locale_to_lang("en_US.UTF-8"), "en_US.UTF-8");
    assert_eq!(apple_locale_to_lang("en_US@rg=uszzzz"), "en_US.UTF-8");
  }

  /// 连接预算（ADR-013/073）：等待用户确认/输入时暂停，答复后把等待时长
  /// 补回截止时间——用户思考不计入连接超时。
  #[test]
  fn connect_budget_pauses_during_user_wait() {
    let mut budget = ConnectBudget::new(Duration::from_millis(200));
    let before = budget.deadline();
    budget.pause();
    std::thread::sleep(Duration::from_millis(30));
    budget.pause();
    budget.resume();
    assert!(
      budget.deadline().saturating_duration_since(before) >= Duration::from_millis(30),
      "暂停期间的等待要补回预算"
    );
  }

  /// 每个远端操作的超时都带操作名：用户看到的失败文案说得出卡在哪一步。
  #[test]
  fn within_names_the_operation_on_timeout() {
    let runtime = tokio::runtime::Builder::new_current_thread()
      .enable_time()
      .build()
      .unwrap();
    let error = runtime
      .block_on(super::within(
        Instant::now(),
        "SSH 握手",
        std::future::pending::<Result<(), russh::Error>>(),
      ))
      .expect_err("截止时间已过应超时");
    assert_eq!(error.to_string(), "SSH 握手 超时");
  }
}
