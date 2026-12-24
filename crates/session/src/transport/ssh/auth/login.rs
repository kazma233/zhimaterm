//! 素材叠加的认证编排（ADR-010）与逐项失败报告。
//!
//! 认证需要真实握手，无头测不了；能无头测的是「密码路门与 `try_password` 能力一致」
//! 这一条规则，其余靠门控 e2e。
//!
//! 这里不挂 `auth` span：认证全程有十几次 `.await`，而 span 守卫不得跨挂起点
//! （ADR-075 §5）。阶段身份靠阶段边界的事件表达。

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Result, bail};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg};
use russh::{AgentAuthError, client, keys};

use super::super::{AUTH_METHODS_TIMEOUT, SessionHandler, within};
use crate::{SshAuth, SshTarget};

/// 本地 ssh-agent 客户端：Unix 域套接字、Windows 命名管道与 Pageant 经 `dynamic`
/// 归成同一个类型，认证编排不必按平台分叉。
type Agent = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

/// 素材叠加认证（ADR-010）：按 agent → 指定私钥 → 密码 的公开顺序逐一尝试，任一成功
/// 即返回；全部失败时逐项报告原因，不做静默降级。密码只在连接前提供（ADR-076）。
pub(in crate::transport) async fn authenticate(
  handle: &mut client::Handle<SessionHandler>,
  target: &SshTarget,
  deadline: Instant,
) -> Result<()> {
  let auth = &target.auth;
  let Some(advertised) = advertised_methods(handle, deadline, &target.user).await? else {
    zhimaterm_base::event!("zhimaterm_session", "ssh.auth_ok", method = "none");
    return Ok(());
  };
  zhimaterm_base::event!(
    "zhimaterm_session",
    "ssh.auth_methods",
    advertised = advertised.to_string()
  );
  let mut failures = AuthFailures::default();

  if auth.use_agent && advertised.allows_publickey() {
    match authenticate_with_agent(handle, deadline, &target.user).await {
      Ok(true) => {
        zhimaterm_base::event!("zhimaterm_session", "ssh.auth_ok", method = "agent");
        return Ok(());
      }
      Ok(false) => failures.rejected("agent", "ssh-agent"),
      Err(error) => {
        let text = auth_failure_text(&error);
        failures.failed("agent", "ssh-agent", &text, "；请确认本地 agent 在运行且已 ssh-add");
      }
    }
  }

  if !auth.key_path.as_os_str().is_empty()
    && advertised.allows_publickey()
    && authenticate_key_step(handle, deadline, target, &mut failures).await?
  {
    return Ok(());
  }

  if let Some(password) = &auth.password
    && try_password(handle, deadline, &target.user, &advertised, password, &mut failures).await
  {
    return Ok(());
  }

  AuthFailures::report(auth, &advertised, failures)
}

/// 指定私钥这一路：返回是否认证成功。失败按「服务端未通过」与「读不了/解不开」分别
/// 记录进清单。
async fn authenticate_key_step(
  handle: &mut client::Handle<SessionHandler>,
  deadline: Instant,
  target: &SshTarget,
  failures: &mut AuthFailures,
) -> Result<bool> {
  let auth = &target.auth;
  let passphrase = auth.key_passphrase.as_deref();
  match authenticate_with_key(handle, deadline, &target.user, &auth.key_path, passphrase).await {
    Ok(true) => {
      zhimaterm_base::event!("zhimaterm_session", "ssh.auth_ok", method = "key");
      Ok(true)
    }
    Ok(false) => {
      // 私钥路径不进错误链与日志（ADR-075 修订段）：失败原因只说「私钥」，
      // 用户只有一份指定私钥，不指路也能对上号
      failures.rejected("key", "私钥");
      Ok(false)
    }
    Err(error) => {
      // 私钥口令不落盘、列表直连也没有输入口（ADR-073）：把补法直接写进
      // 失败原因，用户不必猜「认证失败」是钥匙错还是缺口令。
      let hint = if passphrase.is_none() {
        "；若私钥带口令，请先加入 ssh-agent"
      } else {
        ""
      };
      let text = auth_failure_text(&error);
      failures.failed("key", "私钥", &text, hint);
      Ok(false)
    }
  }
}

/// 认证失败的清单：记「哪种方式、为什么」，并统一成用户可读的收尾措辞。
///
/// 每一种认证方式的失败记录与日志形状相同（事件 + 一句人话），差别只有方法名与
/// 展示名，所以这段规则收在这里，新增认证方式不必再抄一遍。
#[derive(Default)]
struct AuthFailures {
  items: Vec<String>,
}

impl AuthFailures {
  /// 记录一次失败并留下 `ssh.auth_attempt` 事件。
  fn failed(&mut self, method: &'static str, label: &str, reason: &str, hint: &str) {
    zhimaterm_base::event!("zhimaterm_session", "ssh.auth_attempt", method, reason = reason);
    self.items.push(format!("{label}（{reason}{hint}）"));
  }

  /// 服务端明确未通过（没有底层错误文本可报）。
  fn rejected(&mut self, method: &'static str, label: &str) {
    self.failed(method, label, "服务端未通过", "");
  }

  fn push(&mut self, item: String) {
    self.items.push(item);
  }

  fn is_empty(&self) -> bool {
    self.items.is_empty()
  }

  /// 收尾：把「为什么没有一条路走通」讲清楚，一条都不剩时才说「没有素材」。
  fn report(auth: &SshAuth, advertised: &Advertised, mut failures: Self) -> Result<()> {
    // 连接期不再询问临时密码（ADR-076）：密码只能来自连接前的静态素材。
    if !failures.is_empty() && !password_route_open(advertised) {
      // 密码与键盘交互都没被声明：把这一事实说进失败报文，用户不用对着报错猜
      failures.push(format!(
        "服务器只接受 {advertised}，密码与键盘交互均不可用，没有密码可走的路"
      ));
    } else if auth.password.is_none() && password_route_open(advertised) && !failures.is_empty() {
      failures.push("没有提供密码（请在连接前填写或保存密码）".to_owned());
    }
    if failures.is_empty() {
      if auth.is_empty() {
        bail!("没有可用的认证信息：请在连接前启用 ssh-agent、填写私钥文件或密码");
      }
      bail!("服务端不接受任何已提供的认证方式：允许 {advertised}");
    }
    bail!("SSH 认证未通过：{}", failures.items.join("；"))
  }
}

/// 密码路是否可走：password 或 keyboard-interactive 任一被服务端声明即可。
/// 门必须与 [`try_password`] 的能力一致（它对两种方法都会尝试）——只认字面
/// "password" 会把「禁 password、只留 keyboard-interactive」的服务器（堡垒机、2FA 的
/// 常见形态）整段关死，agent 失败后直接收尾而不试密码。
fn password_route_open(advertised: &Advertised) -> bool {
  advertised.allows_password() || advertised.allows_keyboard_interactive()
}

/// 密码素材的尝试顺序：先键盘交互再 password。返回是否认证成功。
///
/// 很多服务器（走 PAM 的、要二次验证的）只提供 keyboard-interactive，只试 password 会
/// 得到一句没头没脑的"认证失败"；两种都试并把原因分开报出来。
async fn try_password(
  handle: &mut client::Handle<SessionHandler>,
  deadline: Instant,
  user: &str,
  advertised: &Advertised,
  password: &str,
  failures: &mut AuthFailures,
) -> bool {
  if advertised.allows_keyboard_interactive() {
    match authenticate_keyboard_interactive(handle, deadline, user, password).await {
      Ok(true) => {
        zhimaterm_base::event!("zhimaterm_session", "ssh.auth_ok", method = "kbd");
        return true;
      }
      Ok(false) => failures.rejected("kbd", "键盘交互"),
      Err(error) => {
        let text = auth_failure_text(&error);
        failures.failed("kbd", "键盘交互", &text, "");
      }
    }
  }

  if advertised.allows_password() {
    let attempt = within(deadline, "使用密码认证", handle.authenticate_password(user, password)).await;
    let attempt = attempt.and_then(|result| match result {
      _ if result.success() => Ok(true),
      _ => rejected(handle),
    });
    match attempt {
      Ok(true) => {
        zhimaterm_base::event!("zhimaterm_session", "ssh.auth_ok", method = "password");
        return true;
      }
      Ok(false) => failures.rejected("password", "密码"),
      Err(error) => {
        let text = auth_failure_text(&error);
        failures.failed("password", "密码", &text, "");
      }
    }
  }

  false
}

/// 认证被拒后的结论：服务端还在就是真的被拒；服务端在认证途中断开按错误报出。
///
/// 会话循环结束时回执通道关闭，russh 把它报成「没有任何方法可继续」的失败回执——
/// 与真正的拒绝区分开，才说得出「失败即断开」这句人话。
fn rejected(handle: &client::Handle<SessionHandler>) -> Result<bool> {
  if handle.is_closed() {
    bail!("服务端在认证时断开了连接，常见于防爆破策略：失败即断开");
  }
  Ok(false)
}

/// 用 ssh-agent 认证：逐把钥匙尝试。全部被服务端拒绝返回 `Ok(false)`；连不上 agent 或
/// agent 出错返回 Err——两者在失败报告里是不同的话。
async fn authenticate_with_agent(
  handle: &mut client::Handle<SessionHandler>,
  deadline: Instant,
  user: &str,
) -> Result<bool> {
  let mut agent = within(deadline, "连接 ssh-agent", connect_agent()).await?;
  let identities = within(deadline, "读取 ssh-agent 钥匙列表", agent.request_identities()).await?;
  if identities.is_empty() {
    bail!("本地 ssh-agent 里没有钥匙（先 ssh-add 再试）");
  }
  let hash = if identities
    .iter()
    .any(|identity| identity.public_key().algorithm().is_rsa())
  {
    rsa_hash(handle, deadline).await?
  } else {
    None
  };
  for identity in &identities {
    if within(
      deadline,
      "使用 ssh-agent 认证",
      try_agent_identity(handle, user, identity, hash, &mut agent),
    )
    .await?
    {
      return Ok(true);
    }
  }
  Ok(false)
}

async fn try_agent_identity(
  handle: &mut client::Handle<SessionHandler>,
  user: &str,
  identity: &AgentIdentity,
  hash: Option<HashAlg>,
  agent: &mut Agent,
) -> Result<bool, russh::Error> {
  let result = match identity {
    AgentIdentity::PublicKey { key, .. } => handle.authenticate_publickey_with(user, key.clone(), hash, agent).await,
    AgentIdentity::Certificate { certificate, .. } => {
      handle
        .authenticate_certificate_with(user, certificate.clone(), hash, agent)
        .await
    }
  };
  // 签名器（agent）的错误归入 russh 错误：agent 掉线与服务端断开在失败报告里同一口径
  let result = result.map_err(|error| match error {
    AgentAuthError::Send(_) => russh::Error::SendError,
    AgentAuthError::Key(error) => russh::Error::Keys(error),
  })?;
  if result.success() {
    Ok(true)
  } else if handle.is_closed() {
    // 认证途中连接断了（防爆破「失败即断开」）：按错误报出，与真正的拒绝区分开
    Err(russh::Error::Disconnect)
  } else {
    Ok(false)
  }
}

/// 连接本地 ssh-agent：地址按平台约定自动发现，不做配置项（ADR-010）。
#[cfg(unix)]
async fn connect_agent() -> Result<Agent, keys::Error> {
  AgentClient::connect_env().await.map(AgentClient::dynamic)
}

/// 连接本地 ssh-agent：先 OpenSSH 代理服务的命名管道，再 Pageant。命名管道忙时 russh
/// 原地重试，由调用方的截止时间兜住。
#[cfg(windows)]
async fn connect_agent() -> Result<Agent, keys::Error> {
  const OPENSSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";
  match AgentClient::connect_named_pipe(OPENSSH_AGENT_PIPE).await {
    Ok(agent) => Ok(agent.dynamic()),
    Err(pipe_error) => AgentClient::connect_pageant()
      .await
      .map(AgentClient::dynamic)
      .map_err(|_| pipe_error),
  }
}

/// 用指定私钥认证：公钥直接取自私钥自身，不需要 `.pub` 旁车文件。
async fn authenticate_with_key(
  handle: &mut client::Handle<SessionHandler>,
  deadline: Instant,
  user: &str,
  path: &Path,
  passphrase: Option<&str>,
) -> Result<bool> {
  let key = load_private_key(path, passphrase)?;
  let hash = if key.algorithm().is_rsa() {
    rsa_hash(handle, deadline).await?
  } else {
    None
  };
  let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
  let result = within(deadline, "使用私钥认证", handle.authenticate_publickey(user, key)).await?;
  if result.success() { Ok(true) } else { rejected(handle) }
}

fn load_private_key(path: &Path, passphrase: Option<&str>) -> Result<keys::PrivateKey> {
  // 私钥路径不进错误文本（ADR-075 修订段）：只报读不了或解不开
  keys::load_secret_key(path, passphrase).map_err(|error| match error {
    keys::Error::IO(error) => anyhow::anyhow!("读不了私钥文件：{error}"),
    keys::Error::KeyIsEncrypted => anyhow::anyhow!("私钥带口令保护，请提供私钥口令"),
    other => anyhow::anyhow!("读不了私钥：{other}"),
  })
}

/// RSA 钥匙的签名哈希：跟服务端声明的 `server-sig-algs` 协商。服务端没有这个扩展时
/// 为 None，russh 退回 SHA-1 形态的 `ssh-rsa`。
async fn rsa_hash(handle: &client::Handle<SessionHandler>, deadline: Instant) -> Result<Option<HashAlg>> {
  Ok(
    within(deadline, "协商 RSA 签名哈希", handle.best_supported_rsa_hash())
      .await?
      .flatten(),
  )
}

/// 键盘交互：把已填的口令填给每个提问。
///
/// 提问可能是口令，也可能是一次性验证码——我们没有连接中途追问用户的通道，所以
/// 统一用这份口令回答，答不上来就让这个方法失败并如实报告。
async fn authenticate_keyboard_interactive(
  handle: &mut client::Handle<SessionHandler>,
  deadline: Instant,
  user: &str,
  password: &str,
) -> Result<bool> {
  let mut reply = within(
    deadline,
    "使用键盘交互认证",
    handle.authenticate_keyboard_interactive_start(user, None::<String>),
  )
  .await?;
  loop {
    match reply {
      client::KeyboardInteractiveAuthResponse::Success => return Ok(true),
      client::KeyboardInteractiveAuthResponse::Failure { .. } => return rejected(handle),
      client::KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
        // 提问轮数由服务端决定：循环的上限是外层截止时间，病态服务器拖不死连接
        let responses = prompts.iter().map(|_| password.to_owned()).collect();
        reply = within(
          deadline,
          "使用键盘交互认证",
          handle.authenticate_keyboard_interactive_respond(responses),
        )
        .await?;
      }
    }
  }
}

/// 认证失败的回显文案。服务端在认证中途断开大多是防爆破策略「失败即断开」
/// （MaxAuthTries=1、堡垒机、fail2ban）——把这句人话带上，用户不用对着底层
/// 错误文本猜。
fn auth_failure_text(error: &anyhow::Error) -> String {
  let disconnected = error.downcast_ref::<russh::Error>().is_some_and(|error| {
    matches!(
      error,
      russh::Error::Disconnect
        | russh::Error::HUP
        | russh::Error::ConnectionTimeout
        | russh::Error::KeepaliveTimeout
        | russh::Error::InactivityTimeout
        | russh::Error::SendError
        | russh::Error::RecvError
        | russh::Error::IO(_)
    )
  });
  let text = format!("{error:#}");
  if disconnected {
    format!("{text}（服务端在认证时断开了连接，常见于防爆破策略：失败即断开）")
  } else {
    text
  }
}

/// 服务端声明支持哪些认证方法。
#[derive(Debug, Clone, Default)]
struct Advertised {
  /// 服务端没有给出名单时为空：这时按"都试一遍"处理，而不是直接判失败
  methods: Vec<String>,
}

impl Advertised {
  fn has(&self, method: &str) -> bool {
    self.methods.iter().any(|allowed| allowed == method)
  }

  fn allows_publickey(&self) -> bool {
    self.unknown() || self.has("publickey")
  }

  fn allows_keyboard_interactive(&self) -> bool {
    self.unknown() || self.has("keyboard-interactive")
  }

  fn allows_password(&self) -> bool {
    self.unknown() || self.has("password")
  }

  fn unknown(&self) -> bool {
    self.methods.is_empty()
  }
}

impl std::fmt::Display for Advertised {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    if self.unknown() {
      f.write_str("未声明")
    } else {
      f.write_str(&self.methods.join(","))
    }
  }
}

/// 以「none」探测服务端的认证方法名单。返回 `None` 表示服务端不需要认证；
/// 查询失败按「都试一遍」处理（名单只是省几次尝试的优化）。
async fn advertised_methods(
  handle: &mut client::Handle<SessionHandler>,
  deadline: Instant,
  user: &str,
) -> Result<Option<Advertised>> {
  // 带惩罚策略的服务器会挂起这类请求：查询有自己的短上限，不值得占用连接预算
  let query_deadline = (Instant::now() + AUTH_METHODS_TIMEOUT).min(deadline);
  match within(query_deadline, "查询服务端认证方式", handle.authenticate_none(user)).await {
    Ok(client::AuthResult::Success) => Ok(None),
    Ok(client::AuthResult::Failure { remaining_methods, .. }) => Ok(Some(Advertised {
      methods: remaining_methods
        .iter()
        .map(|method| <&str>::from(method).to_owned())
        .collect(),
    })),
    Err(error) => {
      // 原因留在诊断日志里，让「没走成捷径」可归因而不是无声消失
      zhimaterm_base::event!(
        "zhimaterm_session",
        "ssh.auth_methods_query_failed",
        reason = format!("{error:#}")
      );
      Ok(Some(Advertised::default()))
    }
  }
}

#[cfg(test)]
mod tests {
  use super::{Advertised, password_route_open};

  /// 密码路门与 try_password 的能力一致（修复回归点）：password、
  /// keyboard-interactive 任一被声明都要尝试静态密码素材。只认 "password" 时，
  /// 「publickey,keyboard-interactive」形态的服务器在 agent 失败后不会尝试
  /// 手头密码，直接按认证失败收尾。
  #[test]
  fn password_route_matches_try_password_capabilities() {
    let advertised = |methods: &[&str]| Advertised {
      methods: methods.iter().copied().map(str::to_owned).collect(),
    };
    assert!(password_route_open(&advertised(&["password"])));
    assert!(password_route_open(&advertised(&["keyboard-interactive"])));
    assert!(password_route_open(&advertised(&["publickey", "keyboard-interactive"])));
    assert!(!password_route_open(&advertised(&["publickey"])));
    // 服务端没给名单：按"都试一遍"处理，门同样开着
    assert!(password_route_open(&Advertised::default()));
  }
}
