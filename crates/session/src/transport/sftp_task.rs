//! 传输任务引擎：单文件上传与下载的状态机（ADR-002 的提交与清理规则、
//! ADR-005 的会话生命周期、ADR-076 的范围裁剪）。
//!
//! 每个任务都是一个独立的异步任务（ADR-077）：一步一步推进，步与步之间让出，
//! 因此传输期间终端的输入输出不受影响。远端操作经 [`RemoteFs`] 抽象：真实实现
//! 包住 russh-sftp 的文件句柄，单测用内存桩验证冲突、提交、清理规则。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use smol::channel::Sender;
use tokio_util::sync::CancellationToken;

use crate::sftp::{RemotePath, SftpEvent, TaskId, TaskOutcome, TaskProgress};

use super::sftp_error::{describe, describe_io};
use super::sftp_temp::{LocalTempFile, RemoteTempFile};

/// 单次分块的字节数。任务总量可达 1 GiB（requirements §6），这里是每步每任务
/// 的推进粒度：保证 shell 命令在大传输中仍按帧被处理。
const CHUNK: usize = 256 * 1024;

/// 单步无进展的判死宽限（ADR-076 放宽自 2 秒）：超时只让本任务失败终态，
/// 不关闭会话。
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_secs(10);
/// 取消时在途一步的宽限：健康连接上它在毫秒内结束，也避免无故丢弃等待中的写入。
const CANCEL_GRACE: Duration = Duration::from_millis(500);
/// 清理自身（删临时文件等）的时限：与宽限合起来保证「可读写时 2 秒内到终态」。
const CLEANUP_BUDGET: Duration = Duration::from_millis(500);

/// 任务事件外发。进度可合并（通道满就丢），终态一定送达（异步等待，不阻塞运行时）。
#[derive(Clone)]
pub(crate) struct Events {
  sender: Sender<SftpEvent>,
}

impl Events {
  pub(crate) fn new(sender: Sender<SftpEvent>) -> Self {
    Self { sender }
  }

  pub(crate) fn progress(&self, task: TaskId, done: u64, total: Option<u64>) {
    let _ = self
      .sender
      .try_send(SftpEvent::Progress(TaskProgress { task, done, total }));
  }

  async fn finished(&self, task: TaskId, outcome: TaskOutcome) {
    let _ = self.sender.send(SftpEvent::Finished { task, outcome }).await;
  }

  /// 通道是否已关闭（UI 丢弃了事件流）：任务无处报告结果时转入清理。
  pub(crate) fn is_closed(&self) -> bool {
    self.sender.is_closed()
  }
}

/// 远端文件系统的操作面。远端路径按原始字节传（`RemotePath`），不走宿主 `Path`：
/// 服务端不保证文件名是 UTF-8。
///
/// `stat` 用 lstat 语义（不跟随符号链接）：上传探针识别既有目录/文件后按规则
/// 拒绝或覆盖；下载符号链接文件时 open_read 在服务端跟随链接，行为不受影响。
///
/// 每个传输任务独占一个实例（ADR-077）：原实现全会话共用一个「当前打开文件」
/// 槽，并发任务会互相顶掉对方的句柄。
pub(crate) trait RemoteFs: Send {
  /// 存在性与元信息；不存在返回 None。
  fn stat(&mut self, path: &RemotePath) -> impl Future<Output = Result<Option<RemoteStat>, String>> + Send;
  /// 打开远端文件供写入：已存在即失败（临时文件防撞）。
  fn open_write_exclusive(&mut self, path: &RemotePath) -> impl Future<Output = Result<(), String>> + Send;
  /// 打开远端文件供写入：截断既有内容（确认覆盖后直写目标，ADR-076）。
  fn open_write_truncate(&mut self, path: &RemotePath) -> impl Future<Output = Result<(), String>> + Send;
  /// 打开远端文件供读取。
  fn open_read(&mut self, path: &RemotePath) -> impl Future<Output = Result<(), String>> + Send;
  /// 写当前打开的文件；返回实际写入字节数（0 视为失败，由调用方判定）。
  fn write(&mut self, bytes: &[u8]) -> impl Future<Output = Result<usize, String>> + Send;
  /// 读当前打开的文件；返回实际读到字节数（0 = EOF）。
  fn read(&mut self, buffer: &mut [u8]) -> impl Future<Output = Result<usize, String>> + Send;
  /// 刷盘并关闭当前打开的文件。
  fn finish(&mut self) -> impl Future<Output = Result<(), String>> + Send;
  /// 丢弃当前打开的文件（取消路径，不刷盘）。
  fn abandon(&mut self);
  /// 不覆盖目标的 rename；目标已存在必须报错。
  fn rename(&mut self, from: &RemotePath, to: &RemotePath) -> impl Future<Output = Result<(), String>> + Send;
  fn unlink(&mut self, path: &RemotePath) -> impl Future<Output = Result<(), String>> + Send;
}

/// `stat` 的结果。
pub(crate) struct RemoteStat {
  pub size: Option<u64>,
  pub is_dir: bool,
}

/// 单步推进的结果。
pub(crate) enum StepOutcome {
  Progressed { done: u64, total: Option<u64> },
  Finished(TaskOutcome),
}

/// 传输方向：决定终态文案里的措辞与「源 → 目标」的拼写顺序。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
  Upload,
  Download,
}

/// 传输两端。两者总是一起出现、且「源 → 目标」的顺序随方向改变，所以合成一个
/// 类型：否则每个终态文案都要各自拼一遍、各自决定谁在前。
pub(crate) struct Endpoints {
  local: PathBuf,
  remote: RemotePath,
}

impl Endpoints {
  /// 「源 → 目标」：上传是本地到远端，下载反之。
  fn route(&self, direction: Direction) -> String {
    match direction {
      Direction::Upload => format!("{} → {}", self.local.display(), self.remote),
      Direction::Download => format!("{} → {}", self.remote, self.local.display()),
    }
  }

  /// 这个方向的失败终态：文案模板共享，只由方向决定措辞。
  fn failed(&self, text: impl FnOnce(&Self) -> String) -> TaskOutcome {
    TaskOutcome::Failed(text(self))
  }
}

/// 一次会话内并发的传输任务，种类在创建时确定。
pub(crate) struct TransferTask {
  id: TaskId,
  kind: TaskKind,
}

enum TaskKind {
  Upload(UploadTask),
  Download(DownloadTask),
}

impl TransferTask {
  pub(crate) fn upload(id: TaskId, local: PathBuf, remote: RemotePath, overwrite: bool) -> Self {
    let temp = RemoteTempFile::new(&remote, "upload", id);
    Self::new(
      id,
      TaskKind::Upload(UploadTask {
        endpoints: Endpoints { local, remote },
        overwrite,
        temp,
        direct_target: false,
        total: 0,
        sent: 0,
        source: None,
        chunk: vec![0; CHUNK],
        chunk_len: 0,
        chunk_sent: 0,
      }),
    )
  }

  pub(crate) fn download(id: TaskId, remote: RemotePath, local: PathBuf, overwrite: bool) -> Self {
    let temp = LocalTempFile::new(&local, "download", id);
    Self::new(
      id,
      TaskKind::Download(DownloadTask {
        endpoints: Endpoints { local, remote },
        overwrite,
        temp,
        total: 0,
        received: 0,
        source_open: false,
        chunk: vec![0; CHUNK],
      }),
    )
  }

  fn new(id: TaskId, kind: TaskKind) -> Self {
    Self { id, kind }
  }

  pub(crate) fn id(&self) -> TaskId {
    self.id
  }

  /// 终态时刻的最终进度：最后一步往往直接给出终态、不再发进度事件，驱动层靠它
  /// 在收尾前补发一次，UI 任务行的计数才追得上终态文本里的数字。
  pub(crate) fn final_progress(&self) -> (u64, Option<u64>) {
    match &self.kind {
      TaskKind::Upload(task) => (task.sent, Some(task.total)),
      TaskKind::Download(task) => (task.received, Some(task.total)),
    }
  }

  /// 推进一步：执行到下一次需要等待 I/O 的点，或直接给出终态。
  pub(crate) async fn step<FS: RemoteFs>(&mut self, fs: &mut FS) -> StepOutcome {
    match &mut self.kind {
      TaskKind::Upload(task) => task.step(fs).await,
      TaskKind::Download(task) => task.step(fs).await,
    }
  }

  /// 取消的收尾清理。文案必须带资源（源 → 目标）：历史行只显示终态文案，
  /// 缺了资源这条记录就不知道取消的是哪次操作。
  pub(crate) async fn cleanup_for_cancel<FS: RemoteFs>(&mut self, fs: &mut FS) -> TaskOutcome {
    match &mut self.kind {
      TaskKind::Upload(task) => {
        fs.abandon();
        let note = task.discard_note(fs).await;
        TaskOutcome::Cancelled(format!("上传已取消：{}{note}", task.endpoints.route(Direction::Upload)))
      }
      TaskKind::Download(task) => {
        fs.abandon();
        let note = task.temp.discard();
        TaskOutcome::Cancelled(format!(
          "下载已取消：{}{note}",
          task.endpoints.route(Direction::Download)
        ))
      }
    }
  }

  /// 连续 10 秒无进展（放宽后的传输超时，ADR-076）只让本任务失败终态，
  /// 不强制关闭会话；远端临时文件无法再清理时在终态带出路径，本地临时文件
  /// 直接清掉。
  pub(crate) async fn timeout_failure<FS: RemoteFs>(&mut self, fs: &mut FS) -> TaskOutcome {
    fs.abandon();
    match &mut self.kind {
      TaskKind::Upload(task) => TaskOutcome::Failed(format!(
        "上传失败：连接无响应，任务超时终止（{}）{}",
        task.endpoints.route(Direction::Upload),
        task.timeout_note()
      )),
      TaskKind::Download(task) => {
        let note = task.temp.discard();
        TaskOutcome::Failed(format!(
          "下载失败：连接无响应，任务超时终止（{}）{note}",
          task.endpoints.route(Direction::Download)
        ))
      }
    }
  }

  /// 资源两端的「源 → 目标」文本，用于异常终态文案。
  fn route(&self) -> String {
    match &self.kind {
      TaskKind::Upload(task) => task.endpoints.route(Direction::Upload),
      TaskKind::Download(task) => task.endpoints.route(Direction::Download),
    }
  }
}

// ---------- 上传 ----------

struct UploadTask {
  endpoints: Endpoints,
  overwrite: bool,
  /// 新文件的临时提交与清理策略；确认覆盖直写目标时不使用（ADR-076）
  temp: RemoteTempFile,
  /// 目标已存在且确认覆盖：直接截断写目标，非原子提交
  direct_target: bool,
  total: u64,
  sent: u64,
  source: Option<std::fs::File>,
  chunk: Vec<u8>,
  chunk_len: usize,
  chunk_sent: usize,
}

impl UploadTask {
  /// 失败/取消时对本次写入目标的清理提示：直写目标说明中间态；临时文件
  /// 尽力删除并在失败时带路径。
  async fn discard_note<FS: RemoteFs>(&mut self, fs: &mut FS) -> String {
    if self.direct_target {
      "；目标文件可能处于直接写入的中间状态".to_owned()
    } else {
      self.temp.discard(fs).await
    }
  }

  /// 超时时连接已不可用，不能再去远端删临时文件：把可能残留的临时路径
  /// 写进终态（ADR-002 清理失败口径）。
  fn timeout_note(&self) -> String {
    if self.direct_target {
      "；目标文件可能处于直接写入的中间状态".to_owned()
    } else {
      format!("；临时文件未能删除：{}", self.temp.temp_path())
    }
  }

  /// 探针：冲突检查（目标已存在且未确认覆盖即失败）、读本地体积、打开两端。
  async fn probe<FS: RemoteFs>(&mut self, fs: &mut FS) -> Result<(), TaskOutcome> {
    let direct_target = match fs.stat(&self.endpoints.remote).await {
      Ok(Some(stat)) => {
        if stat.is_dir {
          return Err(
            self
              .endpoints
              .failed(|ends| format!("上传失败：{} 是目录", ends.remote)),
          );
        }
        if !self.overwrite {
          return Err(
            self
              .endpoints
              .failed(|ends| format!("上传失败：{} 已存在，未覆盖", ends.remote)),
          );
        }
        true
      }
      Ok(None) => false,
      Err(error) => {
        return Err(
          self
            .endpoints
            .failed(|_| format!("上传失败：无法读取远端目标信息：{error}")),
        );
      }
    };
    self.direct_target = direct_target;
    self.total = match std::fs::metadata(&self.endpoints.local) {
      Ok(metadata) => metadata.len(),
      Err(error) => {
        return Err(
          self
            .endpoints
            .failed(|ends| format!("上传失败：无法读取本地文件 {}：{error}", ends.local.display())),
        );
      }
    };
    self.source = match std::fs::File::open(&self.endpoints.local) {
      Ok(file) => Some(file),
      Err(error) => {
        return Err(
          self
            .endpoints
            .failed(|ends| format!("上传失败：无法打开本地文件 {}：{error}", ends.local.display())),
        );
      }
    };
    if self.direct_target {
      if let Err(error) = fs.open_write_truncate(&self.endpoints.remote).await {
        let message = self
          .endpoints
          .failed(|ends| format!("上传失败：无法写远端目标文件 {}：{error}", ends.remote));
        return Err(message);
      }
    } else if let Err(error) = self.temp.begin(fs).await {
      return Err(TaskOutcome::Failed(error));
    }
    Ok(())
  }

  async fn step<FS: RemoteFs>(&mut self, fs: &mut FS) -> StepOutcome {
    if self.source.is_none() {
      if let Err(outcome) = self.probe(fs).await {
        return StepOutcome::Finished(outcome);
      }
      return StepOutcome::Progressed {
        done: 0,
        total: Some(self.total),
      };
    }

    if self.chunk_sent == self.chunk_len {
      let Some(source) = self.source.as_mut() else {
        return StepOutcome::Finished(self.endpoints.failed(|_| "上传失败：本地文件已不可读".to_owned()));
      };
      let mut filled = 0;
      while filled < self.chunk.len() {
        match std::io::Read::read(source, &mut self.chunk[filled..]) {
          Ok(0) => break,
          Ok(count) => filled += count,
          Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
          Err(error) => {
            let note = self.discard_note(fs).await;
            return StepOutcome::Finished(
              self
                .endpoints
                .failed(|_| format!("上传失败：读取本地文件：{error}{note}")),
            );
          }
        }
      }
      self.chunk_len = filled;
      self.chunk_sent = 0;
      if filled == 0 {
        return self.commit(fs).await;
      }
    }

    match fs.write(&self.chunk[self.chunk_sent..self.chunk_len]).await {
      Ok(0) => StepOutcome::Finished(self.endpoints.failed(|_| "上传失败：远端没有接受写入".to_owned())),
      Ok(count) => {
        self.chunk_sent += count;
        self.sent += count as u64;
        StepOutcome::Progressed {
          done: self.sent,
          total: Some(self.total),
        }
      }
      Err(error) => {
        let note = self.discard_note(fs).await;
        StepOutcome::Finished(self.endpoints.failed(|_| format!("上传失败：{error}{note}")))
      }
    }
  }

  /// 提交：直写目标只需刷盘；新文件走临时文件的不覆盖 rename（ADR-002）。
  async fn commit<FS: RemoteFs>(&mut self, fs: &mut FS) -> StepOutcome {
    if self.direct_target {
      return match fs.finish().await {
        Ok(()) => StepOutcome::Finished(TaskOutcome::Completed(format!(
          "已上传 {} 字节到 {}（直接写入）",
          self.sent, self.endpoints.remote
        ))),
        Err(error) => StepOutcome::Finished(self.endpoints.failed(|_| format!("上传失败：{error}"))),
      };
    }
    match self.temp.commit(fs, &self.endpoints.remote).await {
      Ok(()) => StepOutcome::Finished(TaskOutcome::Completed(format!(
        "已上传 {} 字节到 {}",
        self.sent, self.endpoints.remote
      ))),
      Err(message) => StepOutcome::Finished(TaskOutcome::Failed(message)),
    }
  }
}

// ---------- 下载 ----------

struct DownloadTask {
  endpoints: Endpoints,
  overwrite: bool,
  /// 本地临时文件的提交与清理策略；本机只管阶段与流
  temp: LocalTempFile,
  total: u64,
  received: u64,
  source_open: bool,
  chunk: Vec<u8>,
}

impl DownloadTask {
  async fn step<FS: RemoteFs>(&mut self, fs: &mut FS) -> StepOutcome {
    if !self.source_open {
      match fs.stat(&self.endpoints.remote).await {
        Ok(Some(stat)) => {
          if stat.is_dir {
            return StepOutcome::Finished(
              self
                .endpoints
                .failed(|ends| format!("下载失败：{} 是目录", ends.remote)),
            );
          }
          self.total = stat.size.unwrap_or(0);
        }
        Ok(None) => {
          return StepOutcome::Finished(
            self
              .endpoints
              .failed(|ends| format!("下载失败：远端 {} 不存在", ends.remote)),
          );
        }
        Err(error) => {
          return StepOutcome::Finished(
            self
              .endpoints
              .failed(|_| format!("下载失败：无法读取远端文件信息：{error}")),
          );
        }
      }
      if self.endpoints.local.exists() && !self.overwrite {
        return StepOutcome::Finished(
          self
            .endpoints
            .failed(|ends| format!("下载失败：{} 已存在，未覆盖", ends.local.display())),
        );
      }
      if let Err(message) = self.temp.create() {
        return StepOutcome::Finished(TaskOutcome::Failed(message));
      }
      if let Err(error) = fs.open_read(&self.endpoints.remote).await {
        let note = self.temp.discard();
        return StepOutcome::Finished(
          self
            .endpoints
            .failed(|_| format!("下载失败：无法打开远端文件：{error}{note}")),
        );
      }
      self.source_open = true;
      return StepOutcome::Progressed {
        done: 0,
        total: Some(self.total),
      };
    }

    match fs.read(&mut self.chunk).await {
      Err(error) => {
        let note = self.temp.discard();
        StepOutcome::Finished(
          self
            .endpoints
            .failed(|_| format!("下载失败：读取远端文件：{error}{note}")),
        )
      }
      Ok(0) => match self.temp.commit(&self.endpoints.local) {
        Ok(()) => StepOutcome::Finished(TaskOutcome::Completed(format!(
          "已下载 {} 字节到 {}",
          self.received,
          self.endpoints.local.display()
        ))),
        Err(message) => StepOutcome::Finished(TaskOutcome::Failed(message)),
      },
      Ok(count) => {
        if let Err(message) = self.temp.write(&self.chunk[..count]) {
          return StepOutcome::Finished(TaskOutcome::Failed(message));
        }
        self.received += count as u64;
        StepOutcome::Progressed {
          done: self.received,
          total: Some(self.total),
        }
      }
    }
  }
}

// ---------- 驱动 ----------

/// 会话已经结束：远端已不可达，清理做不了也不该再等（ADR-005 的文案不变）。
fn session_end() -> TaskOutcome {
  TaskOutcome::Failed("会话已结束，任务已终止".to_owned())
}

/// 驱动一个任务到终态：逐步推进、单步限时、可取消。返回前补发最终进度与外发终态。
///
/// 取消到来时不再丢弃在途的一步：那一步先跑完（最多 `CANCEL_GRACE`），它若正好走到
/// 终态就认它的结果——小文件或传输末段的提交常常落在这一步里，丢掉它会把「已经
/// 传完并提交」报成「已取消」，还会去 unlink 一个已经 rename 走的临时文件。
/// 只有它没走到终态时才进入取消清理。
///
/// `cancel` 是用户取消（走清理并把临时文件删掉），`ended` 是会话结束（远端已不可达，
/// 文案与旧实现一致）。两者分开，是因为它们能做的事不同：前者还能删临时文件。
pub(crate) async fn drive<FS: RemoteFs>(
  task: TransferTask,
  fs: FS,
  events: Events,
  cancel: CancellationToken,
  ended: CancellationToken,
) {
  drive_with(task, fs, events, cancel, ended, STALL_TIMEOUT).await;
}

/// `drive` 的本体：判死宽限由参数给，单测用短宽限验证判死路径而不真等 10 秒。
async fn drive_with<FS: RemoteFs>(
  task: TransferTask,
  fs: FS,
  events: Events,
  cancel: CancellationToken,
  ended: CancellationToken,
  stall: Duration,
) {
  let id = task.id();
  let mut task = task;
  let mut fs = fs;
  let outcome = loop {
    if ended.is_cancelled() {
      fs.abandon();
      break session_end();
    }
    if cancel.is_cancelled() {
      break settle(&mut task, &mut fs).await;
    }
    // 取消 / 会话结束与「推进一步」的竞态：谁先到谁算
    let step = tokio::select! {
      biased;
      _ = ended.cancelled() => {
        fs.abandon();
        break session_end();
      }
      _ = cancel.cancelled() => {
        break settle(&mut task, &mut fs).await;
      }
      // 单步 10 秒无进展即判死本任务（ADR-076）：不关闭会话
      step = tokio::time::timeout(stall, task.step(&mut fs)) => step,
    };
    match step {
      Ok(StepOutcome::Progressed { done, total }) => events.progress(id, done, total),
      Ok(StepOutcome::Finished(result)) => break result,
      Err(_) => break task.timeout_failure(&mut fs).await,
    }
    // UI 侧丢弃了事件流：结果无处送达，转入取消清理（临时文件仍要清）
    if events.is_closed() {
      break task.cleanup_for_cancel(&mut fs).await;
    }
  };
  // 最终计数先于终态发出：任务行的数字要追得上终态文本里的数字
  let (done, total) = task.final_progress();
  events.progress(id, done, total);
  zhimaterm_base::event!(
    "zhimaterm_session",
    "sftp.task_finished",
    task = id,
    outcome = outcome_kind(&outcome)
  );
  events.finished(id, outcome).await;
}

/// 取消收尾：在途一步先给宽限跑完，它若到达终态（可能是完成）就按它收尾；没到才
/// 中断并清理。清理自身再限时。两次等待都落在「可读写时 2 秒内到终态」的预算内。
async fn settle<FS: RemoteFs>(task: &mut TransferTask, fs: &mut FS) -> TaskOutcome {
  if let Ok(StepOutcome::Finished(outcome)) = tokio::time::timeout(CANCEL_GRACE, task.step(&mut *fs)).await {
    return outcome;
  }
  match tokio::time::timeout(CLEANUP_BUDGET, task.cleanup_for_cancel(fs)).await {
    Ok(outcome) => outcome,
    Err(_) => TaskOutcome::Failed(format!("传输失败：连接无响应，取消后未能清理（{}）", task.route())),
  }
}

/// 传输任务的终态归类：日志只记种类，不记消息原文——终态消息可能带
/// 传输路径（ADR-002），那些属于 UI 与任务行，不进诊断日志。
fn outcome_kind(outcome: &TaskOutcome) -> &'static str {
  match outcome {
    TaskOutcome::Completed(_) => "completed",
    TaskOutcome::Failed(_) => "failed",
    TaskOutcome::Cancelled(_) => "cancelled",
  }
}

// ---------- 真实实现：russh-sftp ----------

/// 每条任务独占的远端文件面：共享 SFTP 会话，持有自己的当前文件句柄。
pub(crate) struct SftpRemoteFs {
  sftp: Arc<SftpSession>,
  current: Option<russh_sftp::client::fs::File>,
}

impl SftpRemoteFs {
  pub(crate) fn new(sftp: Arc<SftpSession>) -> Self {
    Self { sftp, current: None }
  }
}

/// 远端路径回发服务端的形态：原始字节（`raw-string`），有损过的路径会指向
/// 不存在的名字。
fn wire(path: &RemotePath) -> Vec<u8> {
  path.as_bytes().to_vec()
}

impl RemoteFs for SftpRemoteFs {
  async fn stat(&mut self, path: &RemotePath) -> Result<Option<RemoteStat>, String> {
    // lstat：不跟随符号链接。删除树不能穿越链接；下载靠 open_read 的服务端跟随
    match self.sftp.symlink_metadata(wire(path)).await {
      Ok(metadata) => Ok(Some(RemoteStat {
        size: metadata.size,
        is_dir: metadata.is_dir(),
      })),
      Err(russh_sftp::client::error::Error::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(None),
      Err(error) => Err(describe(&error, "")),
    }
  }

  async fn open_write_exclusive(&mut self, path: &RemotePath) -> Result<(), String> {
    let file = self
      .sftp
      .open_with_flags(wire(path), OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE)
      .await
      .map_err(|error| describe(&error, "目标已存在或没有权限"))?;
    self.current = Some(file);
    Ok(())
  }

  async fn open_write_truncate(&mut self, path: &RemotePath) -> Result<(), String> {
    let file = self
      .sftp
      .open_with_flags(wire(path), OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE)
      .await
      .map_err(|error| describe(&error, "没有写入权限或目标不可写"))?;
    self.current = Some(file);
    Ok(())
  }

  async fn open_read(&mut self, path: &RemotePath) -> Result<(), String> {
    let file = self
      .sftp
      .open(wire(path))
      .await
      .map_err(|error| describe(&error, "没有读取权限"))?;
    self.current = Some(file);
    Ok(())
  }

  async fn write(&mut self, bytes: &[u8]) -> Result<usize, String> {
    let Some(file) = self.current.as_mut() else {
      return Err("远端文件没有打开".to_owned());
    };
    // 一次写满这一块：russh-sftp 的 poll_write 按包排队、只在流水线满时等待，
    // 逐包回到任务层会让每一步都重开超时与 select，吞吐与交互延迟双输
    tokio::io::AsyncWriteExt::write_all(file, bytes)
      .await
      .map_err(|error| format!("写入远端文件：{}", describe_io(&error, "可能没有写入权限或空间不足")))?;
    Ok(bytes.len())
  }

  async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, String> {
    let Some(file) = self.current.as_mut() else {
      return Err("远端文件没有打开".to_owned());
    };
    tokio::io::AsyncReadExt::read(file, buffer)
      .await
      .map_err(|error| format!("读取远端文件：{}", describe_io(&error, "可能没有读取权限")))
  }

  async fn finish(&mut self) -> Result<(), String> {
    if let Some(mut file) = self.current.take() {
      // flush 排空在途写入，并在服务端支持时做 fsync；close 等关闭回执
      // （服务端没有 fsync 扩展时 flush 只排空写入，durability 由 rename 前的
      // 顺序请求保证，见 ADR-002 修订）
      tokio::io::AsyncWriteExt::flush(&mut file)
        .await
        .map_err(|error| format!("刷写远端文件：{}", describe_io(&error, "可能没有写入权限或空间不足")))?;
      file
        .close()
        .await
        .map_err(|error| format!("关闭远端文件：{}", describe_io(&error, "")))?;
    }
    Ok(())
  }

  fn abandon(&mut self) {
    self.current = None;
  }

  async fn rename(&mut self, from: &RemotePath, to: &RemotePath) -> Result<(), String> {
    // SFTP v3 的 rename 不带覆盖语义：目标已存在由服务端报错（ADR-002）
    self
      .sftp
      .rename(wire(from), wire(to))
      .await
      .map_err(|error| describe(&error, "目标已存在或没有权限"))
  }

  async fn unlink(&mut self, path: &RemotePath) -> Result<(), String> {
    self
      .sftp
      .remove_file(wire(path))
      .await
      .map_err(|error| describe(&error, "没有权限或目标不是普通文件"))
  }
}

/// 目录项的元信息转文件类型（列表命令与传输探针共用同一口径）。
pub(crate) fn remote_file_type(metadata: &FileAttributes) -> crate::sftp::RemoteFileType {
  match metadata.file_type() {
    russh_sftp::protocol::FileType::Dir => crate::sftp::RemoteFileType::Dir,
    russh_sftp::protocol::FileType::File => crate::sftp::RemoteFileType::File,
    russh_sftp::protocol::FileType::Symlink => crate::sftp::RemoteFileType::Symlink,
    russh_sftp::protocol::FileType::Other => crate::sftp::RemoteFileType::Other,
  }
}

#[cfg(test)]
mod tests {
  use std::path::PathBuf;

  use super::{RemoteFs, RemotePath, RemoteStat, StepOutcome, TransferTask};
  use crate::sftp::TaskOutcome;
  use crate::transport::sftp_temp::{LocalTempFile, RemoteTempFile};
  use crate::transport::test_stub::{LocalFile, StubFs, block_on};

  fn run_to_finish(task: &mut TransferTask, fs: &mut StubFs, max_steps: usize) -> TaskOutcome {
    block_on(async {
      for _ in 0..max_steps {
        if let StepOutcome::Finished(outcome) = task.step(fs).await {
          return outcome;
        }
      }
      panic!("任务在 {max_steps} 步内没有结束");
    })
  }

  fn upload_temp_of(remote: &RemotePath, id: crate::sftp::TaskId) -> RemotePath {
    RemoteTempFile::new(remote, "upload", id).temp_path().clone()
  }

  #[test]
  fn upload_of_a_fresh_file_commits_via_rename() {
    let mut fs = StubFs::new();
    let local = LocalFile::with_content("fresh", b"hello");
    let mut task = TransferTask::upload(1, local.path.clone(), RemotePath::from("/work/a.bin"), false);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
    assert!(matches!(outcome, TaskOutcome::Completed(_)), "{outcome:?}");
    assert_eq!(fs.content_of(&RemotePath::from("/work/a.bin")).unwrap(), b"hello");
    let temp = upload_temp_of(&RemotePath::from("/work/a.bin"), 1);
    assert!(!fs.exists(&temp), "提交后临时文件应已消失");
    assert!(fs.did("rename /work/.a.bin.upload-"), "{:?}", fs.log);
  }

  #[test]
  fn upload_conflict_fails_without_touching_the_target() {
    let mut fs = StubFs::new();
    fs.put_file("/work/a.bin", b"old");
    let local = LocalFile::with_content("conflict", b"new");
    let mut task = TransferTask::upload(1, local.path.clone(), RemotePath::from("/work/a.bin"), false);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
    assert!(
      matches!(&outcome, TaskOutcome::Failed(text) if text.contains("已存在，未覆盖")),
      "{outcome:?}"
    );
    assert_eq!(fs.content_of(&RemotePath::from("/work/a.bin")).unwrap(), b"old");
  }

  #[test]
  fn confirmed_overwrite_writes_the_target_directly_without_temp_file() {
    let mut fs = StubFs::new();
    fs.put_file("/work/a.bin", b"old");
    let local = LocalFile::with_content("overwrite", b"new-content");
    let mut task = TransferTask::upload(1, local.path.clone(), RemotePath::from("/work/a.bin"), true);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
    assert!(
      matches!(&outcome, TaskOutcome::Completed(text) if text.contains("直接写入")),
      "{outcome:?}"
    );
    assert_eq!(fs.content_of(&RemotePath::from("/work/a.bin")).unwrap(), b"new-content");
    let temp = upload_temp_of(&RemotePath::from("/work/a.bin"), 1);
    assert!(!fs.exists(&temp), "直写不应产生临时文件");
    assert!(!fs.did("rename"), "直写不 rename：{:?}", fs.log);
  }

  #[test]
  fn cancelling_an_upload_removes_its_temp_file() {
    let mut fs = StubFs::new();
    let local = LocalFile::with_content("cancel", b"hello");
    let mut task = TransferTask::upload(7, local.path.clone(), RemotePath::from("/work/a.bin"), false);
    let temp = upload_temp_of(&RemotePath::from("/work/a.bin"), 7);
    let mut saw_temp = false;
    for _ in 0..20 {
      match block_on(task.step(&mut fs)) {
        StepOutcome::Progressed { .. } => {
          if fs.exists(&temp) {
            saw_temp = true;
            break;
          }
        }
        StepOutcome::Finished(outcome) => panic!("不应提前结束：{outcome:?}"),
      }
    }
    assert!(saw_temp, "应已在写临时文件");
    let outcome = block_on(task.cleanup_for_cancel(&mut fs));
    assert!(matches!(outcome, TaskOutcome::Cancelled(_)), "{outcome:?}");
    assert!(!fs.exists(&temp), "取消应清理临时文件");
    assert!(!fs.exists(&RemotePath::from("/work/a.bin")), "取消不应提交目标");
  }

  #[test]
  fn upload_of_an_empty_file_still_commits() {
    let mut fs = StubFs::new();
    let local = LocalFile::with_content("empty", b"");
    let mut task = TransferTask::upload(1, local.path.clone(), RemotePath::from("/work/empty.bin"), false);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
    assert!(matches!(outcome, TaskOutcome::Completed(_)), "{outcome:?}");
    assert_eq!(
      fs.content_of(&RemotePath::from("/work/empty.bin")).map(Vec::len),
      Some(0)
    );
  }

  #[test]
  fn download_round_trip_and_conflict() {
    let mut fs = StubFs::new();
    fs.put_file("/work/remote.bin", b"payload");
    let local = LocalFile::with_content("download-target", b"");
    let target = local.path.clone();
    let _ = std::fs::remove_file(&target);
    let mut task = TransferTask::download(1, RemotePath::from("/work/remote.bin"), target.clone(), false);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
    assert!(matches!(outcome, TaskOutcome::Completed(_)), "{outcome:?}");
    assert_eq!(std::fs::read(&target).unwrap(), b"payload");

    // 冲突未确认覆盖即失败且不改目标
    std::fs::write(&target, b"keep").unwrap();
    let mut conflict = TransferTask::download(2, RemotePath::from("/work/remote.bin"), target.clone(), false);
    let outcome = run_to_finish(&mut conflict, &mut fs, 100);
    assert!(
      matches!(&outcome, TaskOutcome::Failed(text) if text.contains("已存在，未覆盖")),
      "{outcome:?}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"keep");
  }

  #[test]
  fn upload_failure_cleanup_keeps_the_temp_path_when_unlink_fails() {
    let mut fs = StubFs::new();
    fs.write_fails = true;
    fs.unlink_fails = true;
    let local = LocalFile::with_content("cleanup", b"hello");
    let mut task = TransferTask::upload(3, local.path.clone(), RemotePath::from("/work/a.bin"), false);
    let outcome = block_on(async {
      for _ in 0..100 {
        if let StepOutcome::Finished(outcome) = task.step(&mut fs).await {
          return outcome;
        }
      }
      panic!("任务没有结束");
    });
    let TaskOutcome::Failed(text) = outcome else {
      panic!("应失败：{outcome:?}");
    };
    assert!(text.contains("临时文件未能删除："), "{text}");
    assert!(text.contains(".a.bin.upload-"), "终态应带临时路径：{text}");
  }

  #[test]
  fn download_failure_cleans_local_temp_file() {
    let mut fs = StubFs::new();
    fs.put_file("/work/remote.bin", b"payload");
    fs.read_fails = true;
    let local = LocalTempFile::new(&PathBuf::from("/tmp/zhimaterm-never-used.bin"), "download", 42);
    let target = local.temp_path().to_path_buf();
    let _ = std::fs::remove_file(&target);
    let mut task = TransferTask::download(42, RemotePath::from("/work/remote.bin"), target.clone(), false);
    let outcome = block_on(async {
      for _ in 0..100 {
        if let StepOutcome::Finished(outcome) = task.step(&mut fs).await {
          return outcome;
        }
      }
      panic!("任务没有结束");
    });
    assert!(matches!(outcome, TaskOutcome::Failed(_)), "失败应进入终态：{outcome:?}");
    assert!(!target.exists(), "失败的本地临时文件应清理");
  }

  #[test]
  fn upload_timeout_failure_names_the_temp_path() {
    let mut fs = StubFs::new();
    let local = LocalFile::with_content("timeout", b"hello");
    let mut task = TransferTask::upload(9, local.path.clone(), RemotePath::from("/work/a.bin"), false);
    let outcome = block_on(task.timeout_failure(&mut fs));
    let TaskOutcome::Failed(text) = outcome else {
      panic!("应失败：{outcome:?}");
    };
    assert!(text.contains("连接无响应"), "{text}");
    assert!(text.contains("/work/.a.bin.upload-"), "{text}");
  }

  /// 取消时在途一步若正好走到提交，终态必须是「完成」而不是「已取消」：小文件
  /// 的提交就落在这一步里，丢掉它会把成功传完的文件报成取消，还会去删一个
  /// 已经 rename 走的临时文件（ADR-077）。
  #[test]
  fn cancel_lets_a_step_that_finishes_report_its_own_outcome() {
    let mut fs = StubFs::new();
    let local = LocalFile::with_content("grace-commit", b"");
    let mut task = TransferTask::upload(11, local.path.clone(), RemotePath::from("/work/empty.bin"), false);
    // 先推进到「本地已打开、还没读块」：下一步就是读块并提交
    block_on(task.step(&mut fs));
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    let (events, rx) = smol::channel::bounded(8);
    block_on(super::drive(
      task,
      fs,
      super::Events::new(events),
      cancel,
      tokio_util::sync::CancellationToken::new(),
    ));
    let outcome = drain_outcome(rx).expect("应收到终态");
    assert!(matches!(outcome, TaskOutcome::Completed(_)), "{outcome:?}");
  }

  /// 取消时在途一步没走到终态：进取消清理，临时文件删掉，终态带两端资源。
  #[test]
  fn cancel_before_the_step_finishes_cleans_up_and_names_both_ends() {
    let fs = StubFs::new();
    let local = LocalFile::with_content("cancel-early", b"hello");
    let task = TransferTask::upload(12, local.path.clone(), RemotePath::from("/work/a.bin"), false);
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    let (events, rx) = smol::channel::bounded(8);
    block_on(super::drive(
      task,
      fs,
      super::Events::new(events),
      cancel,
      tokio_util::sync::CancellationToken::new(),
    ));
    let TaskOutcome::Cancelled(text) = drain_outcome(rx).expect("应收到终态") else {
      panic!("应报取消");
    };
    assert!(text.contains("上传已取消"), "{text}");
    assert!(text.contains("→"), "终态要带两端资源：{text}");
  }

  /// 会话结束优先于任务本身：远端已不可达，不再做任何清理，文案与旧实现一致。
  #[test]
  fn session_end_reports_the_established_message() {
    let fs = StubFs::new();
    let local = LocalFile::with_content("session-end", b"hello");
    let task = TransferTask::upload(13, local.path.clone(), RemotePath::from("/work/a.bin"), false);
    let ended = tokio_util::sync::CancellationToken::new();
    ended.cancel();
    let (events, rx) = smol::channel::bounded(8);
    block_on(super::drive(
      task,
      fs,
      super::Events::new(events),
      tokio_util::sync::CancellationToken::new(),
      ended,
    ));
    assert!(
      matches!(drain_outcome(rx), Some(TaskOutcome::Failed(text)) if text == "会话已结束，任务已终止"),
      "会话结束的文案是既有契约"
    );
  }

  /// UI 丢弃事件流后任务无处报告结果：转入取消清理，临时文件仍要清掉。
  #[test]
  fn a_closed_event_stream_still_cleans_the_temp_file() {
    /// 记录被删除过的远端路径：驱动层拿走桩的所有权后，外层靠这份共享记录
    /// 观察清理是否发生（锁只在同步段持有，不跨 await）。
    struct Recording {
      inner: StubFs,
      unlinked: std::sync::Arc<std::sync::Mutex<Vec<RemotePath>>>,
    }

    impl RemoteFs for Recording {
      async fn stat(&mut self, path: &RemotePath) -> Result<Option<RemoteStat>, String> {
        self.inner.stat(path).await
      }
      async fn open_write_exclusive(&mut self, path: &RemotePath) -> Result<(), String> {
        self.inner.open_write_exclusive(path).await
      }
      async fn open_write_truncate(&mut self, path: &RemotePath) -> Result<(), String> {
        self.inner.open_write_truncate(path).await
      }
      async fn open_read(&mut self, path: &RemotePath) -> Result<(), String> {
        self.inner.open_read(path).await
      }
      async fn write(&mut self, bytes: &[u8]) -> Result<usize, String> {
        self.inner.write(bytes).await
      }
      async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, String> {
        self.inner.read(buffer).await
      }
      async fn finish(&mut self) -> Result<(), String> {
        self.inner.finish().await
      }
      fn abandon(&mut self) {
        self.inner.abandon();
      }
      async fn rename(&mut self, from: &RemotePath, to: &RemotePath) -> Result<(), String> {
        self.inner.rename(from, to).await
      }
      async fn unlink(&mut self, path: &RemotePath) -> Result<(), String> {
        let result = self.inner.unlink(path).await;
        self.unlinked.lock().unwrap().push(path.clone());
        result
      }
    }

    let inner = StubFs::new();
    let local = LocalFile::with_content("events-closed", b"hello");
    let task = TransferTask::upload(14, local.path.clone(), RemotePath::from("/work/a.bin"), false);
    let temp = upload_temp_of(&RemotePath::from("/work/a.bin"), 14);
    let unlinked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (events, rx) = smol::channel::bounded(8);
    // UI 已丢弃事件流：终态无处送达，但临时文件仍必须清理
    drop(rx);
    block_on(super::drive(
      task,
      Recording {
        inner,
        unlinked: std::sync::Arc::clone(&unlinked),
      },
      super::Events::new(events),
      tokio_util::sync::CancellationToken::new(),
      tokio_util::sync::CancellationToken::new(),
    ));
    let unlinked = unlinked.lock().unwrap();
    assert!(unlinked.contains(&temp), "事件流关闭也应清理临时文件：{unlinked:?}");
  }

  /// 从事件流取终态（驱动层把任务吃掉了，只剩事件可读）。
  fn drain_outcome(rx: smol::channel::Receiver<crate::sftp::SftpEvent>) -> Option<TaskOutcome> {
    let mut outcome = None;
    while let Ok(event) = rx.try_recv() {
      if let crate::sftp::SftpEvent::Finished { outcome: got, .. } = event {
        outcome = Some(got);
      }
    }
    outcome
  }

  /// 单步 10 秒无进展判死本任务（ADR-076 口径）：终态是失败、带传输两端，
  /// 不关闭会话。宽限由调用方注入，测试不真等 10 秒。
  #[test]
  fn a_stalled_step_fails_the_task_and_names_the_route() {
    struct NeverWrites(StubFs);
    impl RemoteFs for NeverWrites {
      async fn stat(&mut self, path: &RemotePath) -> Result<Option<RemoteStat>, String> {
        self.0.stat(path).await
      }
      async fn open_write_exclusive(&mut self, path: &RemotePath) -> Result<(), String> {
        self.0.open_write_exclusive(path).await
      }
      async fn open_write_truncate(&mut self, path: &RemotePath) -> Result<(), String> {
        self.0.open_write_truncate(path).await
      }
      async fn open_read(&mut self, path: &RemotePath) -> Result<(), String> {
        self.0.open_read(path).await
      }
      async fn write(&mut self, _bytes: &[u8]) -> Result<usize, String> {
        // 永远不返回：模拟黑洞连接上的写
        std::future::pending().await
      }
      async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, String> {
        self.0.read(buffer).await
      }
      async fn finish(&mut self) -> Result<(), String> {
        self.0.finish().await
      }
      fn abandon(&mut self) {
        self.0.abandon();
      }
      async fn rename(&mut self, from: &RemotePath, to: &RemotePath) -> Result<(), String> {
        self.0.rename(from, to).await
      }
      async fn unlink(&mut self, path: &RemotePath) -> Result<(), String> {
        self.0.unlink(path).await
      }
    }

    let fs = NeverWrites(StubFs::new());
    let local = LocalFile::with_content("stall", b"hello");
    let task = TransferTask::upload(15, local.path.clone(), RemotePath::from("/work/a.bin"), false);
    // 判死宽限注入一个短值：真等 10 秒只是让 CI 变慢，不增加证据
    let (events, rx) = smol::channel::bounded(8);
    block_on(super::drive_with(
      task,
      fs,
      super::Events::new(events),
      tokio_util::sync::CancellationToken::new(),
      tokio_util::sync::CancellationToken::new(),
      std::time::Duration::from_millis(10),
    ));
    let TaskOutcome::Failed(text) = drain_outcome(rx).expect("应收到终态") else {
      panic!("应失败");
    };
    assert!(text.contains("连接无响应"), "{text}");
    assert!(text.contains("/work/a.bin"), "终态要带目标路径：{text}");
  }
}
