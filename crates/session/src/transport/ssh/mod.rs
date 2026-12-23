//! SSH 传输：pump 线程独占 libssh2 会话，照看 shell 通道与 SFTP 子系统。
//!
//! libssh2 的会话不是线程安全的，因此会话对象、通道、SFTP 与所有 libssh2 调用都收在
//! 一个线程里：它用非阻塞模式配合对 socket 的 poll，在一条线程内同时照看 shell 收发、
//! 尺寸变化、结束检测与 SFTP 命令。worker 与 UI 只看到读端、写端、控制端与 SFTP 句柄，
//! 不需要知道这些细节。
//!
//! poll 只能等 fd，唤不醒 smol 通道，所以另有一根唤醒管道（`WakeupHandle`）：任何把
//! 工作交给 pump 的生产者入队后往管道写一字节，pump 就能在同一个 poll 里被命令、
//! resize、关闭与 SFTP 操作立刻打断——空闲时 poll 无限等待，真零唤醒、零轮询。
//!
//! 生命周期按 ADR-005：远端 shell 通道 EOF 即结束整个会话（SFTP 一并关闭）；
//! 会话也随用户关闭、socket 断开或 keepalive 判死而结束。

//!
//! 目录分界（ADR-004 修订）：本文件是 open 编排与跨文件共享的连接原语
//! ——连接预算、connect_tcp、retry/retry_brief、poll_socket 等共享件；
//! 认证与主机信任在 `auth`，pump 与 SFTP 分发在 `pump`。

mod auth;
mod pump;

/// 认证与共享原语清单。
pub(super) use auth::authenticate;
use pump::spawn_pump;

use std::net::{TcpStream, ToSocketAddrs};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ssh2::{BlockDirections, ErrorCode, Session as SshSession};

use super::ConnectAsks;
use super::Transport;
use super::monitor::MONITOR_SCRIPT;
use super::poll::{Events, PollFd, RawSock, as_raw_sock, poll_sockets};
use crate::SshTarget;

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

/// 监控通道建立的独立短上限：监控是可牺牲的增强（打不开只损失底栏数据），
/// 远端对 exec 通道限速时也不能把早已就绪的 shell 拖到整体预算耗尽。
const MONITOR_OPEN_BUDGET: Duration = Duration::from_secs(5);
/// 认证方式查询的独立短上限：它只是"查不到就都试"的优化，慢服务器
/// （惩罚策略挂起请求）不值得为它耗掉预算。
const AUTH_METHODS_TIMEOUT: Duration = Duration::from_secs(5);
/// 单个地址的 TCP 连接超时上限（连接级预算之内：多地址逐一尝试，各自计时）。
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// 唤醒管道退化（写端全关，已无法被打断）时的兜底轮拍上限。
const PUMP_STEP: Duration = Duration::from_millis(50);
/// 待发与待收队列深度：满了就背压，不无限堆内存。
const PIPE_CAPACITY: usize = 64;
/// SFTP 目录命令的完成上限：一次网络往返量级的操作，超时报错；
/// 慢网络下最坏占用 pump 这么久，期间 shell 交互同级延迟（ADR-005 已记录该取舍）。
pub(super) const SFTP_OP_TIMEOUT: Duration = Duration::from_secs(5);
/// 传输任务连续无进展（socket 不就绪）的超时上限（ADR-076 放宽自 2 秒）：
/// 超时只让该任务失败终态，不强制关闭会话。
const STALL_TIMEOUT: Duration = Duration::from_secs(10);
/// env 请求（LANG，ADR-019；COLORTERM，ADR-032）共用的独立预算：libssh2 以 want_reply
/// 发送并等回包，病态服务器不回时最多拖这么久——只损失 env 下发，不侵占 shell 的连接预算。
const LANG_ENV_BUDGET: Duration = Duration::from_secs(5);
/// 监控事件队列深度：样本是 2 秒一拍的瞬态数据，满时丢弃等下一拍即可，
/// 不能为它背压 pump（那会拖住 shell 交互）。
const MONITOR_EVENT_CAPACITY: usize = 8;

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

pub(super) fn open(
  target: &SshTarget,
  columns: usize,
  lines: usize,
  number: usize,
  asks: &mut dyn ConnectAsks,
) -> Result<Transport> {
  let behavior = &target.behavior;
  // 连接全程一个 span：阶段原语（tcp / trust / auth）各自再入栈，退出行的
  // elapsed 把「时间花在哪个阶段」直接摆出来；失败时错误链也带着阶段链
  let _open = zhimaterm_base::span!("zhimaterm_session", "ssh_open");
  let mut budget = ConnectBudget::new(behavior.connect_timeout);

  loop {
    let tcp = connect_tcp(&target.host, target.port, budget.deadline())?;
    tcp.set_nonblocking(true).context("设置 SSH socket 为非阻塞失败")?;
    let socket = as_raw_sock(&tcp);

    let mut session = SshSession::new().context("创建 libssh2 会话失败")?;
    session.set_tcp_stream(tcp);
    session.set_blocking(false);
    // 压缩必须在握手前设置（libssh2 的 method preference 在握手时确定）
    session.set_compress(behavior.compression);

    // 第一段预算：TCP 已连上后的握手。两段式主机信任（ADR-076）：未知/变化的
    // 密钥先在连接外等用户确认，再重连；等待期间仍暂停连接预算。
    retry(&mut session, socket, budget.deadline(), "SSH 握手", |session| {
      session.handshake()
    })?;
    zhimaterm_base::event!("zhimaterm_session", "ssh.handshake_done");
    if let Some(trust) = auth::verify_host_key(&session, target)? {
      drop(session);
      budget.pause();
      let accepted = asks.trust(trust.request.clone())?;
      budget.resume();
      auth::apply_host_trust(target, &trust, accepted)?;
      continue;
    }

    authenticate(&mut session, socket, &mut budget, target)?;

    let mut channel = retry(&mut session, socket, budget.deadline(), "打开 SSH 通道", |session| {
      session.channel_session()
    })?;
    zhimaterm_base::event!("zhimaterm_session", "ssh.channel_open");
    let cols = columns.min(u32::MAX as usize) as u32;
    let rows = lines.min(u32::MAX as usize) as u32;
    retry(&mut session, socket, budget.deadline(), "申请远端 PTY", |_| {
      channel.request_pty(&behavior.term, None, Some((cols, rows, 0, 0)))
    })?;
    zhimaterm_base::event!("zhimaterm_session", "ssh.pty_ready");
    // 客户端 locale（ADR-019 修订）与真彩声明（ADR-032）：env 请求必须先于 shell
    // （pty → env → shell，与 OpenSSH 顺序一致）。都是尽力而为——服务端未配
    // AcceptEnv 会拒绝，不阻断连接；LANG 不再等待回执/上报 applied（ADR-076）。
    let env_deadline = Instant::now() + LANG_ENV_BUDGET;
    if let Some(lang) = client_lang() {
      let _ = retry(&mut session, socket, env_deadline, "发送 LANG", |_| {
        channel.setenv("LANG", &lang)
      });
    }
    let _ = retry(&mut session, socket, env_deadline, "发送 COLORTERM", |_| {
      channel.setenv("COLORTERM", "truecolor")
    });

    retry(&mut session, socket, budget.deadline(), "启动远端 Shell", |_| {
      channel.shell()
    })?;
    zhimaterm_base::event!("zhimaterm_session", "ssh.shell_started");

    // 监控通道独立于 shell：打不开只损失监控（UI 显示原因），不拖垮连接
    let monitor = open_monitor_channel(&mut session, socket);

    let transport = spawn_pump(
      session,
      socket,
      channel,
      monitor,
      target.forwards.clone(),
      behavior.keepalive,
      number,
    )?;
    return Ok(transport);
  }
}

/// 客户端 locale 的 LANG 值（ADR-019）：进程 env 优先；macOS GUI 启动没有
/// LANG，用系统 AppleLocale 补 `.UTF-8`（Terminal.app 同法）。推不出返回
/// None——不发 env，维持服务器默认，与 OpenSSH「有什么发什么」一致。
/// 进程内缓存一次。
pub fn client_lang() -> Option<String> {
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

/// 打开远端监控的 exec 通道。失败以用户可读的原因返回，不作为连接错误。
/// 预算独立于连接预算（MONITOR_OPEN_BUDGET）：病态服务器最多拖这么久，
/// 之后只损失监控，shell 照常 pump。
fn open_monitor_channel(session: &mut SshSession, socket: RawSock) -> Result<ssh2::Channel, String> {
  let deadline = Instant::now() + MONITOR_OPEN_BUDGET;
  let mut channel = retry(session, socket, deadline, "打开监控通道", |session| {
    session.channel_session()
  })
  .map_err(|error| format!("监控通道建立失败：{error:#}"))?;

  match retry(session, socket, deadline, "启动远端监控", |_| {
    channel.exec(MONITOR_SCRIPT)
  }) {
    Ok(()) => Ok(channel),
    Err(error) => Err(format!("远端拒绝监控脚本：{error:#}")),
  }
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

/// 握手与认证阶段的等待：libssh2 返回 EAGAIN 时按它要求的方向等 socket，
/// 直到 `deadline`（由调用方按阶段设定，见 `open`）。
pub(super) fn retry<T>(
  session: &mut SshSession,
  socket: RawSock,
  deadline: Instant,
  operation: &str,
  mut action: impl FnMut(&mut SshSession) -> Result<T, ssh2::Error>,
) -> Result<T> {
  loop {
    match action(session) {
      Ok(value) => return Ok(value),
      Err(error) if is_eagain(&error) => {
        let events = block_events(session);
        wait(socket, events, deadline, operation)?;
      }
      Err(error) => return Err(error).with_context(|| operation.to_owned()),
    }
  }
}

pub(super) fn block_events(session: &SshSession) -> Events {
  match session.block_directions() {
    BlockDirections::Inbound => Events::READ,
    BlockDirections::Outbound => Events::WRITE,
    BlockDirections::Both | BlockDirections::None => Events::READ | Events::WRITE,
  }
}

fn wait(socket: RawSock, events: Events, deadline: Instant, operation: &str) -> Result<()> {
  let remaining = deadline
    .checked_duration_since(Instant::now())
    .with_context(|| format!("{operation} 超时"))?;
  poll_socket(socket, events, remaining, operation)
}

/// 等 socket 就绪。超时不算错误：调用方自己决定是否继续等。
pub(super) fn poll_socket(socket: RawSock, events: Events, timeout: Duration, operation: &str) -> Result<()> {
  let mut fds = [PollFd::new(socket, events)];
  poll_sockets(&mut fds, Some(timeout)).context("等待 SSH socket 就绪失败")?;
  if fds[0].disconnected() {
    bail!("{operation} 期间 SSH 连接已断开");
  }
  Ok(())
}

pub(super) fn is_eagain(error: &ssh2::Error) -> bool {
  matches!(
      error.code(),
      ErrorCode::Session(code) if code == libssh2_sys::LIBSSH2_ERROR_EAGAIN
  )
}

/// 与 [`retry`] 相同的 EAGAIN 重试模式，但动作不借用会话（Sftp 句柄自带所需指针），
/// 且时限是 SFTP_OP_TIMEOUT：pump 在一条目录命令上最多停这么久。
pub(super) fn retry_brief<T>(
  session: &SshSession,
  socket: RawSock,
  operation: &str,
  mut action: impl FnMut() -> Result<T, ssh2::Error>,
) -> Result<T> {
  let deadline = Instant::now() + SFTP_OP_TIMEOUT;
  loop {
    match action() {
      Ok(value) => return Ok(value),
      Err(error) if is_eagain(&error) => {
        let events = block_events(session);
        wait(socket, events, deadline, operation)?;
      }
      Err(error) => return Err(error).with_context(|| operation.to_owned()),
    }
  }
}

#[cfg(test)]
mod tests {
  use std::time::Duration;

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
}
