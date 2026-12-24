//! SFTP 子系统（russh-sftp）：会话懒初始化与请求-响应型命令。
//!
//! 子系统在第一条命令到来时才建立（旧实现是同一条懒初始化路径，ADR-005 修订），
//! 用一把异步锁做单飞：并发命令里只有一个去开通道，其余等它结束；失败不缓存，
//! 下一条命令会再试。
//!
//! 预算只有一份：**建立子系统整条链路**（开通道 → 请求子系统 → 等回执 → 握手）
//! 共用一个 5 秒上限，请求-响应型命令各自再有一个 5 秒上限（一次网络往返量级）。
//! 两处都必须包住全部等待：只包住其中几步会让「5 秒」变成「5 秒加一个无上限」，
//! 而这条 await 就在主循环的命令分支里——它卡住时取消命令也进不来。

use std::sync::Arc;
use std::time::Duration;

use russh::Channel;
use russh::client::{self, Msg};
use russh_sftp::client::{Config as SftpConfig, SftpSession};
use russh_sftp::protocol::FileAttributes;

use super::{ChannelReply, SessionHandler, await_channel_reply};
use crate::sftp::{RemoteEntry, RemotePath, SftpCommand};
use crate::transport::sftp_error::describe;
use crate::transport::sftp_task::remote_file_type;

/// 请求-响应型命令的单次预算（一次网络往返量级）。
const SFTP_OP_TIMEOUT: Duration = Duration::from_secs(5);
/// 建立子系统的整条链路预算：开通道、请求子系统、回执与版本协商共用一份。
const SFTP_OPEN_BUDGET: Duration = Duration::from_secs(5);

/// 会话级 SFTP：共享会话与懒初始化。
pub(super) struct Sftp {
  handle: Arc<client::Handle<SessionHandler>>,
  /// None = 还没建立（或上次失败）。锁保证并发命令里只有一个去开子系统。
  session: tokio::sync::Mutex<Option<Arc<SftpSession>>>,
}

impl Sftp {
  pub(super) fn new(handle: Arc<client::Handle<SessionHandler>>) -> Self {
    Self {
      handle,
      session: tokio::sync::Mutex::new(None),
    }
  }

  /// 取（必要时建立）SFTP 会话。失败原因按人话返回给这条命令。
  ///
  /// 超时覆盖整条建立链路：中途放弃时锁随 future 一起释放、`session` 仍是 None，
  /// 下一条命令重试。
  pub(super) async fn session(&self) -> Result<Arc<SftpSession>, String> {
    let mut guard = self.session.lock().await;
    if let Some(session) = guard.as_ref() {
      return Ok(session.clone());
    }
    let session = tokio::time::timeout(SFTP_OPEN_BUDGET, open(&self.handle))
      .await
      .map_err(|_| "启动 SFTP 子系统超时".to_owned())??;
    *guard = Some(session.clone());
    Ok(session)
  }

  /// 执行一条请求-响应型命令并回执。超时、子系统不可用与操作失败都回执为
  /// 用户可读文本，并留一条诊断日志（路径不进日志，ADR-075 修订段）。
  pub(super) async fn run_command(&self, command: SftpCommand) {
    let session = match self.session().await {
      Ok(session) => session,
      Err(error) => {
        command.fail(error).await;
        return;
      }
    };
    use SftpCommand::*;
    match command {
      Realpath { path, reply } => {
        let result = bounded("解析远端路径", canonicalize(&session, &path)).await;
        let _ = reply.send(result).await;
      }
      ReadDir { path, reply } => {
        let result = bounded("读取远端目录", read_dir(&session, &path)).await;
        let _ = reply.send(result).await;
      }
      Stat { path, reply } => {
        let result = bounded("读取远端元信息", stat_entry(&session, &path)).await;
        let _ = reply.send(result).await;
      }
      Mkdir { path, mode, reply } => {
        let result = bounded("创建远端目录", mkdir(&session, &path, mode)).await;
        let _ = reply.send(result).await;
      }
      RemoveFile { path, reply } => {
        let result = bounded("删除远端文件", remove_file(&session, &path)).await;
        let _ = reply.send(result).await;
      }
      RemoveDir { path, reply } => {
        let result = bounded("删除远端目录", remove_dir(&session, &path)).await;
        let _ = reply.send(result).await;
      }
      Rename { from, to, reply } => {
        let result = bounded("重命名远端条目", rename(&session, &from, &to)).await;
        let _ = reply.send(result).await;
      }
      // 任务型命令与取消由 pump 分流，走不到这里；回执错误以防调用方挂等
      StartUpload { reply, .. } | StartDownload { reply, .. } => {
        let _ = reply.send(Err("任务命令没有进入调度".to_owned())).await;
      }
      Cancel { .. } => {}
    }
  }
}

/// 建立子系统。调用方的 `session()` 已经把整条链路包在一个预算里，这里不再
/// 逐段设上限——分段预算加起来不等于总预算，而且会让「5 秒」实际变成更长。
async fn open(handle: &client::Handle<SessionHandler>) -> Result<Arc<SftpSession>, String> {
  let _open = zhimaterm_base::span!("zhimaterm_session", "sftp_open");
  let mut channel = handle
    .channel_open_session()
    .await
    .map_err(|error| format!("无法打开 SFTP 通道：{error:#}"))?;
  channel
    .request_subsystem(true, "sftp")
    .await
    .map_err(|error| format!("无法启动 SFTP 子系统：{error:#}"))?;
  await_reply(&mut channel).await?;
  let config = SftpConfig {
    // 每请求超时只作兜底：慢链路上流水线排队会被它误判（russh-sftp #118），
    // 判死权威是任务级 10 秒规则（ADR-077）
    request_timeout_secs: 120,
    ..Default::default()
  };
  let session = SftpSession::new_with_config(channel.into_stream(), config)
    .await
    .map_err(|error| format!("无法启动 SFTP 子系统：{}", describe(&error, "")))?;
  zhimaterm_base::event!("zhimaterm_session", "sftp.ready");
  Ok(Arc::new(session))
}

/// 等子系统请求的回执：拒绝时只有 Failure，没有原因，只能自己给一句人话。
/// 通道上还会有窗口调整之类的旁路消息，跳过继续等；Eof 意味着请求不会被应答了。
async fn await_reply(channel: &mut Channel<Msg>) -> Result<(), String> {
  match await_channel_reply(channel, true).await {
    Some(ChannelReply::Accepted) => Ok(()),
    Some(ChannelReply::Rejected) => Err("远端拒绝 SFTP 子系统".to_owned()),
    None => Err("SFTP 通道在子系统确认前关闭".to_owned()),
  }
}

/// 单条命令的预算与失败漏斗：超时与错误都回传原因短语，并写一条带操作名的诊断日志。
async fn bounded<T>(operation: &'static str, future: impl Future<Output = Result<T, String>>) -> Result<T, String> {
  match tokio::time::timeout(SFTP_OP_TIMEOUT, future).await {
    Ok(Ok(value)) => Ok(value),
    Ok(Err(error)) => {
      zhimaterm_base::event!("zhimaterm_session", "sftp.command_failed", operation, error = &error);
      Err(error)
    }
    Err(_) => {
      zhimaterm_base::event!(
        "zhimaterm_session",
        "sftp.command_failed",
        operation,
        error = "操作超时"
      );
      Err("操作超时".to_owned())
    }
  }
}

/// 远端路径按原始字节发给服务端（`raw-string`）：有损过的路径会指向不存在的名字。
type WirePath = Vec<u8>;

fn wire(path: &RemotePath) -> WirePath {
  path.as_bytes().to_vec()
}

async fn canonicalize(session: &Arc<SftpSession>, path: &RemotePath) -> Result<RemotePath, String> {
  let canonical = session
    .canonicalize(wire(path))
    .await
    .map_err(|error| describe(&error, ""))?;
  Ok(RemotePath::from(canonical.into_bytes()))
}

/// 列目录：条目名按原始字节保留（`\` 在服务端是合法文件名字符），完整路径按
/// POSIX 语义拼出；`.` 与 `..` 由 russh-sftp 的迭代器滤掉。
async fn read_dir(session: &Arc<SftpSession>, path: &RemotePath) -> Result<Vec<RemoteEntry>, String> {
  let listing = session
    .read_dir(wire(path))
    .await
    .map_err(|error| describe(&error, "可能没有权限或不是目录"))?;
  let mut entries = Vec::new();
  for entry in listing {
    let name = entry.file_name().into_bytes();
    let metadata = entry.metadata();
    let full_path = path.join(&name);
    entries.push(RemoteEntry {
      path: full_path,
      name: String::from_utf8_lossy(&name).into_owned(),
      file_type: remote_file_type(&metadata),
      size: metadata.size,
      perm: metadata.permissions,
    });
  }
  Ok(entries)
}

async fn stat_entry(session: &Arc<SftpSession>, path: &RemotePath) -> Result<RemoteEntry, String> {
  let metadata = session
    .symlink_metadata(wire(path))
    .await
    .map_err(|error| describe(&error, ""))?;
  let name = path
    .file_name()
    .map(|name| String::from_utf8_lossy(name).into_owned())
    .unwrap_or_else(|| path.display().into_owned());
  Ok(RemoteEntry {
    name,
    path: path.clone(),
    file_type: remote_file_type(&metadata),
    size: metadata.size,
    perm: metadata.permissions,
  })
}

/// 建目录（ADR-002 修订）：先按服务端默认权限创建，再尽力设为请求的 mode；
/// 服务端拒绝设置权限时目录仍按默认权限建成。
async fn mkdir(session: &Arc<SftpSession>, path: &RemotePath, mode: u32) -> Result<(), String> {
  session
    .create_dir(wire(path))
    .await
    .map_err(|error| describe(&error, "目标已存在或没有权限"))?;
  if mode == 0 {
    return Ok(());
  }
  let attributes = FileAttributes {
    permissions: Some(mode),
    ..Default::default()
  };
  if let Err(error) = session.set_metadata(wire(path), attributes).await {
    zhimaterm_base::event!(
      "zhimaterm_session",
      "sftp.mkdir_mode_rejected",
      error = describe(&error, "")
    );
  }
  Ok(())
}

async fn remove_file(session: &Arc<SftpSession>, path: &RemotePath) -> Result<(), String> {
  session
    .remove_file(wire(path))
    .await
    .map_err(|error| describe(&error, "可能没有权限或目标不是普通文件"))
}

async fn remove_dir(session: &Arc<SftpSession>, path: &RemotePath) -> Result<(), String> {
  session
    .remove_dir(wire(path))
    .await
    .map_err(|error| describe(&error, "目录非空或没有权限"))
}

async fn rename(session: &Arc<SftpSession>, from: &RemotePath, to: &RemotePath) -> Result<(), String> {
  // SFTP v3 的 rename 不带覆盖语义：目标已存在由服务端报错（ADR-002）
  session
    .rename(wire(from), wire(to))
    .await
    .map_err(|error| describe(&error, "目标已存在或没有权限"))
}
