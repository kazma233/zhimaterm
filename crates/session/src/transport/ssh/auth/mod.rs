//! SSH 认证与主机信任（ADR-004/010、ADR-002 修订、ADR-077）。
//!
//! 目录分界按变更轴：
//! - 本文件：russh 的回调适配（[`SessionHandler`]）、回调交给连接编排的旁路结论
//!   （[`HandlerFindings`]）与客户端配置；
//! - [`host_trust`]：受管 `known_hosts` 的比对、落盘与跨连接文件锁；
//! - [`login`]：素材叠加的认证编排与逐项失败报告。
//!
//! 主机密钥的校验点是 russh 的 `check_server_key` 回调：握手签名验证之后、任何认证
//! 素材发出之前。回调里没有 UI，未通过时只把结论记进 [`HandlerFindings`] 并拒绝握手，
//! 由 `open` 在连接外取回、经用户确认后重新发起连接（ADR-076 两段式）。

use std::borrow::Cow;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::Result;
use russh::keys::{HashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{client, compression};
use tokio::sync::Notify;

use super::TrustRequest;
use crate::SshBehavior;
use host_trust::verify_recorded_key;

pub(in crate::transport) mod host_trust;
pub(in crate::transport) mod login;

/// 连续多少个 keepalive 间隔无入向数据判死：russh 在第 N + 1 次到期时以
/// `alive_timeouts > keepalive_max` 判死，取 2 即连续 3 个间隔（ADR-013）。
const KEEPALIVE_MAX_UNANSWERED: usize = 2;

/// russh 的客户端回调：握手时按受管记录校验主机密钥，会话结束时记下断连原因。
pub(in crate::transport) struct SessionHandler {
  findings: HandlerFindings,
  host: String,
  port: u16,
}

/// russh 回调交给连接编排与 pump 的两项结论。两者消费者不同（握手结论只在连接期
/// 取一次、断连原因只在会话结束时读），所以分别存放；`disconnect_ready` 让等待方
/// 在原因写入时被唤醒，不必轮询。
#[derive(Clone, Default)]
pub(in crate::transport) struct HandlerFindings(Arc<SharedFindings>);

#[derive(Default)]
struct SharedFindings {
  /// `check_server_key` 的结论：`None` 表示已记录且匹配
  host_check: Mutex<Option<HostCheck>>,
  /// 断连原因；russh 在关闭各通道之前调用 `disconnected`，shell 读任务拿到终态时它已就位
  disconnect: Mutex<Option<DisconnectCause>>,
  /// `disconnect` 写入时通知一次（`notify_one` 会留下一枚许可，先写后等等不丢）
  disconnect_ready: Notify,
}

/// 会话结束的原因，用于 shell 未经正常退出就结束时归因。
#[derive(Debug, Clone, Copy)]
pub(in crate::transport) enum DisconnectCause {
  /// 服务端发来 DISCONNECT
  ByServer,
  /// 传输层出错；`true` 表示 keepalive 判死
  Failed { keepalive_timeout: bool },
}

/// `check_server_key` 留给连接编排的结论。
pub(in crate::transport) enum HostCheck {
  /// 需要用户确认：主机未记录，或记录的密钥与出示的不同
  /// （大体积的公钥装箱：结论只是握手失败时的旁路数据，不值得撑大整个枚举）
  Trust(Box<HostTrust>),
  /// 受管记录读不了：无从比对，按不可信处理
  Unreadable(anyhow::Error),
}

/// 两段式主机信任第一阶段的结果载荷：待确认请求与服务端出示的密钥本体。
pub(in crate::transport) struct HostTrust {
  pub request: TrustRequest,
  /// 服务端出示的公钥，确认后原样落盘
  key: PublicKey,
}

fn lock_or_recover<T>(cell: &Mutex<T>) -> MutexGuard<'_, T> {
  // 结论只是归因用的旁路数据：别的线程恐慌过也不影响读出已写入的部分
  cell.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SessionHandler {
  pub(in crate::transport) fn new(host: &str, port: u16) -> Self {
    Self {
      findings: HandlerFindings::default(),
      host: host.to_owned(),
      port,
    }
  }

  pub(in crate::transport) fn findings(&self) -> HandlerFindings {
    self.findings.clone()
  }
}

impl HandlerFindings {
  /// 取走握手期的主机信任结论（只取一次：重连后是新会话、新结论）。
  pub(in crate::transport) fn take_host_check(&self) -> Option<HostCheck> {
    lock_or_recover(&self.0.host_check).take()
  }

  /// 等断连原因就位（上限由调用方给）：russh 先关通道队列、后调 `disconnected`，
  /// 不等这一下，keepalive 判死会被说成笼统的断线。原因已经写过时立即返回。
  pub(in crate::transport) async fn await_disconnect(&self, budget: Duration) -> Option<DisconnectCause> {
    let ready = async {
      loop {
        // 先登记等待再查值：`notify_one` 留许可，不会漏掉两次检查之间写入的通知
        let notified = self.0.disconnect_ready.notified();
        if let Some(cause) = *lock_or_recover(&self.0.disconnect) {
          return Some(cause);
        }
        notified.await;
      }
    };
    tokio::time::timeout(budget, ready).await.ok().flatten()
  }
}

impl client::Handler for SessionHandler {
  type Error = russh::Error;

  async fn check_server_key(&mut self, server_public_key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
    let _trust = zhimaterm_base::span!("zhimaterm_session", "trust");
    // 证书形态的主机密钥按它认证的那把公钥比对
    let key = server_public_key.public_key();
    let algorithm = key.algorithm().to_string();
    let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
    let check = match verify_recorded_key(&self.host, self.port, &key) {
      Ok(None) => {
        zhimaterm_base::event!(
          "zhimaterm_session",
          "ssh.host_trust",
          outcome = "known",
          algorithm = &algorithm,
          fingerprint = &fingerprint
        );
        return Ok(true);
      }
      Ok(Some(trust)) => HostCheck::Trust(Box::new(trust)),
      Err(error) => {
        zhimaterm_base::event!(
          "zhimaterm_session",
          "ssh.host_trust",
          outcome = "store_error",
          algorithm = &algorithm,
          fingerprint = &fingerprint
        );
        HostCheck::Unreadable(error.context(format!("主机密钥记录不可读，无法与 {} 比对", self.host)))
      }
    };
    lock_or_recover(&self.findings.0.host_check).replace(check);
    Ok(false)
  }

  async fn disconnected(&mut self, reason: client::DisconnectReason<Self::Error>) -> Result<(), Self::Error> {
    let cause = match reason {
      client::DisconnectReason::ReceivedDisconnect(info) => {
        zhimaterm_base::event!(
          "zhimaterm_session",
          "ssh.disconnect_received",
          reason_code = format!("{:?}", info.reason_code)
        );
        DisconnectCause::ByServer
      }
      client::DisconnectReason::Error(error) => {
        zhimaterm_base::event!(
          "zhimaterm_session",
          "ssh.transport_ended",
          keepalive_timeout = matches!(error, russh::Error::KeepaliveTimeout),
          error = format!("{error}")
        );
        DisconnectCause::Failed {
          keepalive_timeout: matches!(error, russh::Error::KeepaliveTimeout),
        }
      }
    };
    *lock_or_recover(&self.findings.0.disconnect) = Some(cause);
    self.findings.0.disconnect_ready.notify_one();
    Ok(())
  }
}

/// russh 客户端配置：心跳与压缩算法都在握手时确定，必须在建会话前给定。
pub(in crate::transport) fn client_config(behavior: &SshBehavior) -> Arc<client::Config> {
  // Config 是 non_exhaustive：只能从默认值起逐项改
  let mut config = client::Config::default();
  config.nodelay = true;
  config.keepalive_interval = behavior.keepalive;
  config.keepalive_max = KEEPALIVE_MAX_UNANSWERED;
  if behavior.compression {
    // russh 的 `Preferred::COMPRESSED` 仍把 none 排在最前，等于不压缩：按 OpenSSH 客户端
    // 的偏好自报，压缩算法在前、none 兜底
    config.preferred.compression = Cow::Owned(vec![compression::ZLIB_LEGACY, compression::ZLIB, compression::NONE]);
  }
  Arc::new(config)
}
