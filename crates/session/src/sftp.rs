//! SFTP 协议层：UI 与 SSH pump 之间的命令契约（见 ADR-005）。
//!
//! SFTP subsystem 与终端 channel 共享同一个 russh 会话，协议调用都归 pump 线程上的
//! 异步任务执行。这里只定义两侧的契约：UI 持有可克隆的 `SftpHandle`，命令经有界
//! 通道直达 pump，结果经 oneshot 通道返回。错误一律是格式化好的用户可读原因短语——
//! 不含「xxx失败：」的动作前缀（由调用方按场景拼接），协议层不跨线程传播结构化错误。

use std::borrow::Cow;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};

use smol::channel::{Receiver, Sender, bounded};

/// SFTP 命令队列上限：满了由发送方等待，不在 pump 侧无限堆积。
const COMMAND_QUEUE_CAPACITY: usize = 32;

/// 远端文件类型。符号链接单列：删除时不跟随，展示时要标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteFileType {
  File,
  Dir,
  Symlink,
  Other,
}

/// 远端路径：按原始字节保存 SFTP 线上的 POSIX 路径。
///
/// 服务端不保证文件名是 UTF-8（russh-sftp 的 `raw-string` 就为此存在），所以路径
/// 不能落在 `PathBuf` 上：Windows 的 `Path` 要求合法 UTF-16，把非 UTF-8 字节塞进去
/// 只能是有损或未定义。这里保存线上的字节，只有展示时才做有损转换。
///
/// 分隔符固定 `/`：`std::path::Path::join` 走宿主平台语义，Windows 上会插入 `\`，
/// 而服务端把 `\` 当普通文件名字符，拼出来的路径会指向错误的远端位置。
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RemotePath(Vec<u8>);

impl RemotePath {
  pub fn from_bytes(bytes: impl Into<Vec<u8>>) -> Self {
    Self(bytes.into())
  }

  /// 线上字节；发往服务端的唯一形态。
  pub fn as_bytes(&self) -> &[u8] {
    &self.0
  }

  /// 展示形态：非 UTF-8 字节按替换字符显示。只用于 UI 与错误文案，不用于回发。
  pub fn display(&self) -> Cow<'_, str> {
    String::from_utf8_lossy(&self.0)
  }

  /// 按 POSIX 语义拼接子项名（目录为空时落到根）。
  pub fn join(&self, name: impl AsRef<[u8]>) -> Self {
    let name = name.as_ref();
    let trimmed = self.0.strip_suffix(b"/").unwrap_or(&self.0);
    if trimmed.is_empty() {
      let mut joined = Vec::with_capacity(name.len() + 1);
      joined.push(b'/');
      joined.extend_from_slice(name);
      return Self(joined);
    }
    let mut joined = Vec::with_capacity(trimmed.len() + name.len() + 1);
    joined.extend_from_slice(trimmed);
    joined.push(b'/');
    joined.extend_from_slice(name);
    Self(joined)
  }

  /// 父目录。根没有父目录；相对路径没有分隔符时也没有。
  pub fn parent(&self) -> Option<Self> {
    let trimmed = self.0.strip_suffix(b"/").unwrap_or(&self.0);
    let index = trimmed.iter().rposition(|&byte| byte == b'/')?;
    if index == 0 {
      return Some(Self(b"/".to_vec()));
    }
    Some(Self(trimmed[..index].to_vec()))
  }

  /// 最后一段的名字字节；根与空路径没有名字。
  pub fn file_name(&self) -> Option<&[u8]> {
    let trimmed = self.0.strip_suffix(b"/").unwrap_or(&self.0);
    if trimmed.is_empty() {
      return None;
    }
    let name = match trimmed.iter().rposition(|&byte| byte == b'/') {
      Some(index) => &trimmed[index + 1..],
      None => trimmed,
    };
    (!name.is_empty()).then_some(name)
  }

  /// 本地路径的字节形态：Unix 取原始字节，Windows 取 WTF-8 编码。
  /// 上传时需要把本地文件名当远端名字用，这一步是两者的接缝。
  pub fn name_of(path: &Path) -> Vec<u8> {
    path.file_name().unwrap_or(path.as_os_str()).as_encoded_bytes().to_vec()
  }
}

impl fmt::Display for RemotePath {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.display())
  }
}

impl From<Vec<u8>> for RemotePath {
  fn from(bytes: Vec<u8>) -> Self {
    Self(bytes)
  }
}

impl From<&[u8]> for RemotePath {
  fn from(bytes: &[u8]) -> Self {
    Self(bytes.to_vec())
  }
}

impl From<&str> for RemotePath {
  fn from(path: &str) -> Self {
    Self(path.as_bytes().to_vec())
  }
}

impl From<String> for RemotePath {
  fn from(path: String) -> Self {
    Self(path.into_bytes())
  }
}

impl From<&String> for RemotePath {
  fn from(path: &String) -> Self {
    Self(path.as_bytes().to_vec())
  }
}

impl From<&RemotePath> for RemotePath {
  fn from(path: &RemotePath) -> Self {
    path.clone()
  }
}

impl From<&&str> for RemotePath {
  fn from(path: &&str) -> Self {
    Self(path.as_bytes().to_vec())
  }
}

impl From<&Path> for RemotePath {
  fn from(path: &Path) -> Self {
    Self(OsStr::as_encoded_bytes(path.as_os_str()).to_vec())
  }
}

impl From<PathBuf> for RemotePath {
  fn from(path: PathBuf) -> Self {
    Self::from(path.as_path())
  }
}

impl From<&PathBuf> for RemotePath {
  fn from(path: &PathBuf) -> Self {
    Self::from(path.as_path())
  }
}

/// 远端目录条目或 stat 结果。路径按远端（POSIX）语义解释，不落本地文件系统。
#[derive(Clone, Debug)]
pub struct RemoteEntry {
  /// 文件名的展示形态（非 UTF-8 字节按替换字符显示）
  pub name: String,
  /// 完整远端路径；回发服务端时只用它，展示走 `path.display()`
  pub path: RemotePath,
  pub file_type: RemoteFileType,
  pub size: Option<u64>,
  /// POSIX mode（含文件类型位，展示权限时只取低 12 位）；服务端未提供时为 None
  pub perm: Option<u32>,
}

/// 请求-响应类命令的回执通道；pump 恰好发送一次。
type Reply<T> = Sender<Result<T, String>>;

/// 传输任务的标识，由 pump 分配。
pub type TaskId = u64;

/// UI -> pump。目录操作是一次网络往返量级的请求-响应；
/// 任务型操作（单文件上传/下载）注册后经事件流报告进度与终态；目录树传输与
/// 递归删除已随 ADR-076 退役。
pub(crate) enum SftpCommand {
  Realpath {
    path: RemotePath,
    reply: Reply<RemotePath>,
  },
  ReadDir {
    path: RemotePath,
    reply: Reply<Vec<RemoteEntry>>,
  },
  Stat {
    path: RemotePath,
    reply: Reply<RemoteEntry>,
  },
  Mkdir {
    path: RemotePath,
    mode: u32,
    reply: Reply<()>,
  },
  /// 删除文件或符号链接（不跟随链接）
  RemoveFile {
    path: RemotePath,
    reply: Reply<()>,
  },
  /// 删除空目录；非空时由服务端报错（ADR-002/076）
  RemoveDir {
    path: RemotePath,
    reply: Reply<()>,
  },
  /// 重命名：不得覆盖既有目标，目标存在时报错（ADR-002）
  Rename {
    from: RemotePath,
    to: RemotePath,
    reply: Reply<()>,
  },
  /// 上传本地文件到远端。覆盖已确认的目标必须传 `overwrite = true`，
  /// false 时目标已存在即失败（ADR-002）。回执任务 id，结果走事件流。
  StartUpload {
    local: PathBuf,
    remote: RemotePath,
    overwrite: bool,
    reply: Reply<TaskId>,
  },
  /// 下载远端文件到本地。提交规则与上传对称。
  StartDownload {
    remote: RemotePath,
    local: PathBuf,
    overwrite: bool,
    reply: Reply<TaskId>,
  },
  /// 请求取消任务：在途一步在宽限内走到终态即认它的结果（可能是完成），
  /// 否则进入取消清理（ADR-077）。
  Cancel {
    task: TaskId,
  },
}

impl SftpCommand {
  /// 以错误回执这条命令：用于 subsystem 无法启动、事件通道已关闭等
  /// 命令本身执行不了的场景，调用方不该因此永远等不到回执。
  pub(crate) async fn fail(self, message: String) {
    // 各变体的回执类型不同，不能并成同一个 match 臂。
    match self {
      SftpCommand::Realpath { reply, .. } => {
        let _ = reply.send(Err(message)).await;
      }
      SftpCommand::ReadDir { reply, .. } => {
        let _ = reply.send(Err(message)).await;
      }
      SftpCommand::Stat { reply, .. } => {
        let _ = reply.send(Err(message)).await;
      }
      SftpCommand::Mkdir { reply, .. } => {
        let _ = reply.send(Err(message)).await;
      }
      SftpCommand::RemoveFile { reply, .. } => {
        let _ = reply.send(Err(message)).await;
      }
      SftpCommand::RemoveDir { reply, .. } => {
        let _ = reply.send(Err(message)).await;
      }
      SftpCommand::Rename { reply, .. } => {
        let _ = reply.send(Err(message)).await;
      }
      SftpCommand::StartUpload { reply, .. } => {
        let _ = reply.send(Err(message)).await;
      }
      SftpCommand::StartDownload { reply, .. } => {
        let _ = reply.send(Err(message)).await;
      }
      // 取消是单向通知，没有回执可失败
      SftpCommand::Cancel { .. } => {}
    }
  }
}

/// 任务的进度快照。进度可合并：pump 侧通道满时允许丢弃中间进度，
/// 终态不受影响（ADR-001：可合并事件与可靠事件分开）。
#[derive(Clone, Debug)]
pub struct TaskProgress {
  pub task: TaskId,
  /// 已传输字节数
  pub done: u64,
  /// 总字节数（探测成功后给出）
  pub total: Option<u64>,
}

/// 任务的终态。消息是给用户看的文本；临时文件清理失败时终态里必须带路径（ADR-002）。
#[derive(Clone, Debug)]
pub enum TaskOutcome {
  Completed(String),
  Failed(String),
  Cancelled(String),
}

/// pump -> UI 的任务事件。
#[derive(Clone, Debug)]
pub enum SftpEvent {
  Progress(TaskProgress),
  Finished { task: TaskId, outcome: TaskOutcome },
}

/// 任务事件的接收端：随 `SftpHandle` 一起交给 UI（见 `ControlEvent::SftpReady`）。
pub struct SftpEvents {
  events: Receiver<SftpEvent>,
}

impl SftpEvents {
  pub(crate) fn new(events: Receiver<SftpEvent>) -> Self {
    Self { events }
  }

  /// 任一任务事件；pump 已退出且事件取尽时返回 None。
  pub async fn recv(&self) -> Option<SftpEvent> {
    self.events.recv().await.ok()
  }
}

/// 任务事件通道上限：进度可丢弃（try_send），终态用等待发送保证送达。
pub(crate) const EVENT_QUEUE_CAPACITY: usize = 64;

/// SSH 会话的 SFTP 句柄：可克隆，随会话存活；会话关闭后调用报明确错误。
#[derive(Clone)]
pub struct SftpHandle {
  commands: Sender<SftpCommand>,
}

impl SftpHandle {
  /// 建全部通道：句柄与事件流给 UI，事件发送端与命令接收端交给 pump。
  pub(crate) fn open() -> (Self, Sender<SftpEvent>, SftpEvents, Receiver<SftpCommand>) {
    let (sender, commands) = bounded(COMMAND_QUEUE_CAPACITY);
    let (event_tx, event_rx) = bounded(EVENT_QUEUE_CAPACITY);
    (Self { commands: sender }, event_tx, SftpEvents::new(event_rx), commands)
  }

  /// 解析远端路径（` "." ` 通常是登录目录）。
  pub async fn realpath(&self, path: impl Into<RemotePath>) -> Result<RemotePath, String> {
    let (reply, receiver) = bounded(1);
    self
      .send(SftpCommand::Realpath {
        path: path.into(),
        reply,
      })
      .await?;
    self.receive(receiver).await
  }

  pub async fn list(&self, path: impl Into<RemotePath>) -> Result<Vec<RemoteEntry>, String> {
    let (reply, receiver) = bounded(1);
    self
      .send(SftpCommand::ReadDir {
        path: path.into(),
        reply,
      })
      .await?;
    self.receive(receiver).await
  }

  pub async fn stat(&self, path: impl Into<RemotePath>) -> Result<RemoteEntry, String> {
    let (reply, receiver) = bounded(1);
    self
      .send(SftpCommand::Stat {
        path: path.into(),
        reply,
      })
      .await?;
    self.receive(receiver).await
  }

  pub async fn mkdir(&self, path: impl Into<RemotePath>, mode: u32) -> Result<(), String> {
    let (reply, receiver) = bounded(1);
    self
      .send(SftpCommand::Mkdir {
        path: path.into(),
        mode,
        reply,
      })
      .await?;
    self.receive(receiver).await
  }

  pub async fn remove_file(&self, path: impl Into<RemotePath>) -> Result<(), String> {
    let (reply, receiver) = bounded(1);
    self
      .send(SftpCommand::RemoveFile {
        path: path.into(),
        reply,
      })
      .await?;
    self.receive(receiver).await
  }

  pub async fn remove_dir(&self, path: impl Into<RemotePath>) -> Result<(), String> {
    let (reply, receiver) = bounded(1);
    self
      .send(SftpCommand::RemoveDir {
        path: path.into(),
        reply,
      })
      .await?;
    self.receive(receiver).await
  }

  pub async fn rename(&self, from: impl Into<RemotePath>, to: impl Into<RemotePath>) -> Result<(), String> {
    let (reply, receiver) = bounded(1);
    self
      .send(SftpCommand::Rename {
        from: from.into(),
        to: to.into(),
        reply,
      })
      .await?;
    self.receive(receiver).await
  }

  /// 开始上传。立即返回任务 id；进度与终态经 [`SftpEvents`] 报告。
  pub async fn start_upload(
    &self,
    local: impl Into<PathBuf>,
    remote: impl Into<RemotePath>,
    overwrite: bool,
  ) -> Result<TaskId, String> {
    let (reply, receiver) = bounded(1);
    self
      .send(SftpCommand::StartUpload {
        local: local.into(),
        remote: remote.into(),
        overwrite,
        reply,
      })
      .await?;
    self.receive(receiver).await
  }

  /// 开始下载。立即返回任务 id；进度与终态经 [`SftpEvents`] 报告。
  pub async fn start_download(
    &self,
    remote: impl Into<RemotePath>,
    local: impl Into<PathBuf>,
    overwrite: bool,
  ) -> Result<TaskId, String> {
    let (reply, receiver) = bounded(1);
    self
      .send(SftpCommand::StartDownload {
        remote: remote.into(),
        local: local.into(),
        overwrite,
        reply,
      })
      .await?;
    self.receive(receiver).await
  }

  /// 请求取消任务。在途一步若在宽限内走到终态（可能是完成）就认它的结果，
  /// 否则进入取消清理；任务不存在时无效果（ADR-077）。
  pub fn cancel_task(&self, task: TaskId) {
    let _ = self.commands.try_send(SftpCommand::Cancel { task });
  }

  async fn send(&self, command: SftpCommand) -> Result<(), String> {
    self
      .commands
      .send(command)
      .await
      .map_err(|_| "SFTP 会话已关闭".to_owned())
  }

  async fn receive<T>(&self, receiver: Receiver<Result<T, String>>) -> Result<T, String> {
    receiver.recv().await.map_err(|_| "SFTP 会话已关闭".to_owned())?
  }
}

#[cfg(test)]
mod tests {
  use super::{RemotePath, SftpHandle};

  /// pump 侧通道关闭后（会话结束），句柄调用必须立刻报错而不是挂起：
  /// 「会话关闭后 SFTP 句柄立即失效」是 requirements 的硬性要求。
  #[test]
  fn commands_fail_fast_after_the_pump_side_is_dropped() {
    let (handle, _event_tx, _events, commands) = SftpHandle::open();
    drop(commands);

    let error = smol::block_on(handle.realpath(".")).expect_err("应报会话已关闭");
    assert!(error.contains("已关闭"), "{error}");
  }

  /// 取消入口（SFTP 面板任务区的「取消」按钮）必须把带任务 id 的取消命令
  /// 送进通道：这是 UI 到 pump 的唯一取消路径，pump 侧语义另有 e2e 覆盖。
  #[test]
  fn cancel_task_queues_a_cancel_command_with_the_task_id() {
    let (handle, _event_tx, _events, commands) = SftpHandle::open();

    handle.cancel_task(7);

    let command = smol::block_on(commands.recv()).expect("命令通道应收到取消命令");
    assert!(matches!(command, super::SftpCommand::Cancel { task: 7 }));
  }

  /// 远端路径拼接固定 `/`：宿主平台语义（Windows 的 `\`）绝不能插进来，服务端
  /// 把 `\` 当普通文件名字符。
  #[test]
  fn remote_paths_always_use_posix_separators() {
    let work = RemotePath::from("/work");
    assert_eq!(work.join("a.txt").as_bytes(), b"/work/a.txt");
    assert_eq!(RemotePath::from("/work/").join("a.txt").as_bytes(), b"/work/a.txt");
    assert_eq!(RemotePath::from("/").join("a.txt").as_bytes(), b"/a.txt");
    assert_eq!(RemotePath::default().join("a.txt").as_bytes(), b"/a.txt");
  }

  /// 非 UTF-8 的远端名字按原始字节往返，只有展示形态是有损的（ADR-077 的
  /// `raw-string` 承诺）：有损过的路径回发出去会指向不存在的名字。
  #[test]
  fn remote_paths_keep_non_utf8_bytes() {
    let name = b"caf\xe9.txt";
    let path = RemotePath::from("/home").join(name);
    assert_eq!(path.as_bytes(), b"/home/caf\xe9.txt");
    assert_eq!(path.file_name(), Some(name.as_slice()));
    assert_eq!(path.display(), "/home/caf\u{fffd}.txt");
    assert_eq!(
      path.parent().map(|parent| parent.as_bytes().to_vec()),
      Some(b"/home".to_vec())
    );
    // 再拼一次仍然是原始字节：有损只发生在 Display
    assert_eq!(path.join(b"x").as_bytes(), b"/home/caf\xe9.txt/x");
  }

  /// 父目录与文件名的边界：根没有父目录，末尾分隔符不参与判定。
  #[test]
  fn remote_path_parent_and_name_stop_at_the_root() {
    assert_eq!(RemotePath::from("/").parent(), None);
    assert_eq!(RemotePath::from("/").file_name(), None);
    assert_eq!(
      RemotePath::from("/a").parent().map(|p| p.as_bytes().to_vec()),
      Some(b"/".to_vec())
    );
    assert_eq!(RemotePath::from("/a/b/").file_name(), Some(b"b".as_slice()));
  }
}
