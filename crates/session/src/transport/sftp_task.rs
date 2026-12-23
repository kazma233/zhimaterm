//! 传输任务引擎：单文件上传与下载的状态机（ADR-002 的提交与清理规则、
//! ADR-005 的分轮推进、ADR-076 的范围裁剪）。
//!
//! 每个任务每轮最多推进一个小块，返回 `Blocked` 时本轮让出 pump 去照看 shell，
//! 这是「传输期间终端仍可交互」的结构保证。远端操作经 [`RemoteFs`] 抽象：
//! 真实实现包住 `ssh2::Sftp` 的非阻塞语义（流式读写按 `Blocked` 让出，目录类
//! 操作在短超时内同步完成）；单测用内存桩验证冲突、提交、清理与阻塞恢复。

use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use ssh2::OpenFlags;

use crate::sftp::{TaskId, TaskOutcome};

use super::poll::RawSock;
use super::sftp_temp::{LocalTempFile, RemoteTempFile};
use super::ssh::retry_brief;

/// 单次分块的字节数。任务总量可达 1 MiB 分块（requirements §6），这里是
/// 每轮每任务的推进粒度：保证 shell 命令在大传输中仍按帧被处理。
const CHUNK: usize = 256 * 1024;

/// 远端文件系统的操作面。路径按远端 POSIX 语义解释。
///
/// `stat` 用 lstat 语义（不跟随符号链接）：上传探针识别既有目录/文件后按规则
/// 拒绝或覆盖；下载符号链接文件时 open_read 在服务端跟随链接，行为不受影响。
pub(crate) trait RemoteFs {
  /// 存在性与元信息；不存在返回 None。
  fn stat(&mut self, path: &Path) -> Result<Option<RemoteStat>, String>;
  /// 打开远端文件供写入：已存在即失败（临时文件防撞）。
  fn open_write_exclusive(&mut self, path: &Path) -> Result<(), String>;
  /// 打开远端文件供写入：截断既有内容（确认覆盖后直写目标，ADR-076）。
  fn open_write_truncate(&mut self, path: &Path) -> Result<(), String>;
  /// 打开远端文件供读取。
  fn open_read(&mut self, path: &Path) -> Result<(), String>;
  /// 写当前打开的文件；`Blocked` 表示 socket 未就绪，本轮让出。
  fn write(&mut self, bytes: &[u8]) -> Result<StreamProgress, String>;
  /// 读当前打开的文件；读到 0 字节表示 EOF。
  fn read(&mut self, buffer: &mut [u8]) -> Result<StreamProgress, String>;
  /// 刷盘并关闭当前打开的文件。
  fn finish(&mut self) -> Result<(), String>;
  /// 丢弃当前打开的文件（取消路径，不刷盘）。
  fn abandon(&mut self);
  /// 不覆盖目标的 rename；目标已存在必须报错。
  fn rename(&mut self, from: &Path, to: &Path) -> Result<(), String>;
  fn unlink(&mut self, path: &Path) -> Result<(), String>;
}

/// `stat` 的结果。
pub(crate) struct RemoteStat {
  pub size: Option<u64>,
  pub is_dir: bool,
}

/// 流式读写的单次进展。
pub(crate) enum StreamProgress {
  /// 字节数；读路径 0 表示 EOF
  Done(usize),
  /// EAGAIN：需要等 socket
  Blocked,
}

/// 任务的单步推进结果。
#[derive(Debug)]
pub(crate) enum StepOutcome {
  /// 有实质进展（字节或删除计数）
  Progressed {
    done: u64,
    total: Option<u64>,
  },
  /// 等 socket，本轮让出
  Blocked,
  Finished(TaskOutcome),
}

/// 一次会话内并发的传输任务，种类在创建时确定。
pub(crate) struct TransferTask {
  id: TaskId,
  kind: TaskKind,
  cancelled: bool,
  /// 连续无进展（Blocked）的起点；有进展即清空。stall 检测依据。
  blocked_since: Option<Instant>,
}

enum TaskKind {
  Upload(UploadTask),
  Download(DownloadTask),
}

impl TransferTask {
  pub(crate) fn upload(id: TaskId, local: PathBuf, remote: PathBuf, overwrite: bool) -> Self {
    let temp = RemoteTempFile::new(&remote, "upload", id);
    Self::new(
      id,
      TaskKind::Upload(UploadTask {
        local,
        remote,
        overwrite,
        temp,
        target_exists: false,
        direct_target: false,
        sink_open: false,
        total: 0,
        sent: 0,
        source: None,
        chunk: vec![0; CHUNK],
        chunk_len: 0,
        chunk_sent: 0,
        phase: UploadPhase::Probe,
      }),
    )
  }

  pub(crate) fn download(id: TaskId, remote: PathBuf, local: PathBuf, overwrite: bool) -> Self {
    let temp = LocalTempFile::new(&local, "download", id);
    Self::new(
      id,
      TaskKind::Download(DownloadTask {
        remote,
        local,
        overwrite,
        temp,
        total: 0,
        received: 0,
        source_open: false,
        chunk: vec![0; CHUNK],
        phase: DownloadPhase::Probe,
      }),
    )
  }

  fn new(id: TaskId, kind: TaskKind) -> Self {
    Self {
      id,
      kind,
      cancelled: false,
      blocked_since: None,
    }
  }

  pub(crate) fn id(&self) -> TaskId {
    self.id
  }

  pub(crate) fn cancel(&mut self) {
    self.cancelled = true;
  }

  /// 连续 Blocked 的时长；没有在等 socket 时为 None。
  pub(crate) fn blocked_for(&self) -> Option<std::time::Duration> {
    self.blocked_since.map(|since| since.elapsed())
  }

  /// 终态时刻的最终进度。最后一步往往直接返回终态、不再发进度事件，pump
  /// 靠它在收尾前补发一次，UI 任务行的计数才追得上终态文本里的数字。
  pub(crate) fn final_progress(&self) -> (u64, Option<u64>) {
    match &self.kind {
      TaskKind::Upload(task) => (task.sent, Some(task.total)),
      TaskKind::Download(task) => (task.received, Some(task.total)),
    }
  }

  /// 推进一步。取消检查在最前：无论执行到哪个阶段都能停。
  pub(crate) fn step(&mut self, fs: &mut dyn RemoteFs) -> StepOutcome {
    let outcome = if self.cancelled {
      StepOutcome::Finished(self.cleanup_for_cancel(fs))
    } else {
      match &mut self.kind {
        TaskKind::Upload(task) => task.step(fs),
        TaskKind::Download(task) => task.step(fs),
      }
    };
    match outcome {
      StepOutcome::Blocked => {
        self.blocked_since.get_or_insert_with(Instant::now);
      }
      _ => self.blocked_since = None,
    }
    outcome
  }

  /// 取消的收尾清理。文案必须带资源（源 → 目标）：历史行只显示终态文案，
  /// 缺了资源这条记录就不知道取消的是哪次操作。
  fn cleanup_for_cancel(&mut self, fs: &mut dyn RemoteFs) -> TaskOutcome {
    match &mut self.kind {
      TaskKind::Upload(task) => {
        fs.abandon();
        let note = task.discard_note(fs);
        TaskOutcome::Cancelled(format!(
          "上传已取消：{} → {}{note}",
          task.local.display(),
          task.remote.display()
        ))
      }
      TaskKind::Download(task) => {
        fs.abandon();
        let note = task.temp.discard();
        TaskOutcome::Cancelled(format!(
          "下载已取消：{} → {}{note}",
          task.remote.display(),
          task.local.display()
        ))
      }
    }
  }

  /// 连续 10 秒无进展（放宽后的传输超时，ADR-076）只让本任务失败终态，
  /// 不强制关闭会话；远端临时文件无法再清理时在终态带出路径，本地临时文件
  /// 直接清掉。
  pub(crate) fn timeout_failure(&mut self, fs: &mut dyn RemoteFs) -> TaskOutcome {
    fs.abandon();
    match &mut self.kind {
      TaskKind::Upload(task) => {
        let note = task.timeout_note();
        TaskOutcome::Failed(format!(
          "上传失败：连接无响应，任务超时终止（{} → {}）{note}",
          task.local.display(),
          task.remote.display()
        ))
      }
      TaskKind::Download(task) => {
        let note = task.temp.discard();
        TaskOutcome::Failed(format!(
          "下载失败：连接无响应，任务超时终止（{} → {}）{note}",
          task.remote.display(),
          task.local.display()
        ))
      }
    }
  }
}

// ---------- 上传 ----------

enum UploadPhase {
  /// 冲突检查、打开本地源文件
  Probe,
  /// 分块读本地 → 写远端（新文件写临时文件，确认覆盖直写目标）
  Stream,
  /// 刷盘提交；临时文件路径在此转为目标
  Commit,
}

struct UploadTask {
  local: PathBuf,
  remote: PathBuf,
  overwrite: bool,
  /// 新文件的临时提交与清理策略；确认覆盖直写目标时不使用（ADR-076）
  temp: RemoteTempFile,
  target_exists: bool,
  /// 目标已存在且确认覆盖：直接截断写目标，非原子提交
  direct_target: bool,
  /// 远端写端是否已打开（打开操作没有 Blocked 返回，用标志记忆）
  sink_open: bool,
  total: u64,
  sent: u64,
  source: Option<std::fs::File>,
  chunk: Vec<u8>,
  chunk_len: usize,
  chunk_sent: usize,
  phase: UploadPhase,
}

impl UploadTask {
  /// 失败/取消时对本次写入目标的清理提示：直写目标说明中间态；临时文件
  /// 尽力删除并在失败时带路径。
  fn discard_note(&mut self, fs: &mut dyn RemoteFs) -> String {
    if self.direct_target {
      "；目标文件可能处于直接写入的中间状态".to_owned()
    } else {
      self.temp.discard(fs)
    }
  }

  /// 超时时连接已不可用，不能再去远端删临时文件：把可能残留的临时路径
  /// 写进终态（ADR-002 清理失败口径）。
  fn timeout_note(&self) -> String {
    if self.direct_target {
      "；目标文件可能处于直接写入的中间状态".to_owned()
    } else {
      format!("；临时文件未能删除：{}", self.temp.temp_path().display())
    }
  }

  fn step(&mut self, fs: &mut dyn RemoteFs) -> StepOutcome {
    match self.phase {
      UploadPhase::Probe => {
        match fs.stat(&self.remote) {
          Ok(Some(stat)) => {
            self.target_exists = true;
            if stat.is_dir {
              return StepOutcome::Finished(TaskOutcome::Failed(format!(
                "上传失败：{} 是目录",
                self.remote.display()
              )));
            }
            if !self.overwrite {
              return StepOutcome::Finished(TaskOutcome::Failed(format!(
                "上传失败：{} 已存在，未覆盖",
                self.remote.display()
              )));
            }
          }
          Ok(None) => {}
          Err(error) => {
            return StepOutcome::Finished(TaskOutcome::Failed(format!("上传失败：{error}")));
          }
        }
        self.direct_target = self.target_exists && self.overwrite;
        match std::fs::metadata(&self.local) {
          Ok(metadata) => self.total = metadata.len(),
          Err(error) => {
            return StepOutcome::Finished(TaskOutcome::Failed(format!(
              "上传失败：读不到本地文件 {}：{error}",
              self.local.display()
            )));
          }
        }
        match std::fs::File::open(&self.local) {
          Ok(file) => self.source = Some(file),
          Err(error) => {
            return StepOutcome::Finished(TaskOutcome::Failed(format!(
              "上传失败：打不开本地文件 {}：{error}",
              self.local.display()
            )));
          }
        }
        self.phase = UploadPhase::Stream;
        StepOutcome::Progressed {
          done: 0,
          total: Some(self.total),
        }
      }
      UploadPhase::Stream => {
        if !self.sink_open {
          let open = if self.direct_target {
            fs.open_write_truncate(&self.remote)
              .map_err(|error| format!("上传失败：{error}"))
          } else {
            self.temp.begin(fs)
          };
          if let Err(error) = open {
            return StepOutcome::Finished(TaskOutcome::Failed(error));
          }
          self.sink_open = true;
        }
        if self.chunk_sent == self.chunk_len {
          let Some(source) = self.source.as_mut() else {
            return StepOutcome::Finished(TaskOutcome::Failed("上传失败：本地文件已不可读".to_owned()));
          };
          let mut filled = 0;
          while filled < self.chunk.len() {
            match source.read(&mut self.chunk[filled..]) {
              Ok(0) => break,
              Ok(count) => filled += count,
              Err(error) if error.kind() == ErrorKind::Interrupted => continue,
              Err(error) => {
                return StepOutcome::Finished(TaskOutcome::Failed(format!("上传失败：读取本地文件出错：{error}")));
              }
            }
          }
          self.chunk_len = filled;
          self.chunk_sent = 0;
          if filled == 0 {
            self.phase = UploadPhase::Commit;
            return StepOutcome::Progressed {
              done: self.sent,
              total: Some(self.total),
            };
          }
        }
        match fs.write(&self.chunk[self.chunk_sent..self.chunk_len]) {
          Ok(StreamProgress::Done(count)) => {
            self.chunk_sent += count;
            self.sent += count as u64;
            StepOutcome::Progressed {
              done: self.sent,
              total: Some(self.total),
            }
          }
          Ok(StreamProgress::Blocked) => StepOutcome::Blocked,
          Err(error) => {
            let cleanup = self.discard_note(fs);
            StepOutcome::Finished(TaskOutcome::Failed(format!("上传失败：{error}{cleanup}")))
          }
        }
      }
      UploadPhase::Commit => {
        self.sink_open = false;
        if self.direct_target {
          return match fs.finish() {
            Ok(()) => StepOutcome::Finished(TaskOutcome::Completed(format!(
              "已上传 {} 字节到 {}（直接写入）",
              self.sent,
              self.remote.display()
            ))),
            Err(error) => StepOutcome::Finished(TaskOutcome::Failed(format!("上传失败：{error}"))),
          };
        }
        match self.temp.commit(fs, &self.remote) {
          Ok(()) => StepOutcome::Finished(TaskOutcome::Completed(format!(
            "已上传 {} 字节到 {}",
            self.sent,
            self.remote.display()
          ))),
          Err(message) => StepOutcome::Finished(TaskOutcome::Failed(message)),
        }
      }
    }
  }
}

// ---------- 下载 ----------

enum DownloadPhase {
  Probe,
  Stream,
  Commit,
}

struct DownloadTask {
  remote: PathBuf,
  local: PathBuf,
  overwrite: bool,
  /// 本地临时文件的提交与清理策略；本机只管阶段与流
  temp: LocalTempFile,
  total: u64,
  received: u64,
  source_open: bool,
  chunk: Vec<u8>,
  phase: DownloadPhase,
}

impl DownloadTask {
  fn step(&mut self, fs: &mut dyn RemoteFs) -> StepOutcome {
    match self.phase {
      DownloadPhase::Probe => {
        match fs.stat(&self.remote) {
          Ok(Some(stat)) => {
            if stat.is_dir {
              return StepOutcome::Finished(TaskOutcome::Failed(format!(
                "下载失败：{} 是目录",
                self.remote.display()
              )));
            }
            self.total = stat.size.unwrap_or(0);
          }
          Ok(None) => {
            return StepOutcome::Finished(TaskOutcome::Failed(format!(
              "下载失败：远端 {} 不存在",
              self.remote.display()
            )));
          }
          Err(error) => {
            return StepOutcome::Finished(TaskOutcome::Failed(format!("下载失败：{error}")));
          }
        }
        if self.local.exists() && !self.overwrite {
          return StepOutcome::Finished(TaskOutcome::Failed(format!(
            "下载失败：{} 已存在，未覆盖",
            self.local.display()
          )));
        }
        if let Err(message) = self.temp.create() {
          return StepOutcome::Finished(TaskOutcome::Failed(message));
        }
        self.phase = DownloadPhase::Stream;
        StepOutcome::Progressed {
          done: 0,
          total: Some(self.total),
        }
      }
      DownloadPhase::Stream => {
        if !self.source_open {
          if let Err(error) = fs.open_read(&self.remote) {
            return StepOutcome::Finished(TaskOutcome::Failed(format!("下载失败：{error}")));
          }
          self.source_open = true;
        }
        match fs.read(&mut self.chunk) {
          Ok(StreamProgress::Done(0)) => {
            self.phase = DownloadPhase::Commit;
            StepOutcome::Progressed {
              done: self.received,
              total: Some(self.total),
            }
          }
          Ok(StreamProgress::Done(count)) => {
            if let Err(message) = self.temp.write(&self.chunk[..count]) {
              return StepOutcome::Finished(TaskOutcome::Failed(message));
            }
            self.received += count as u64;
            StepOutcome::Progressed {
              done: self.received,
              total: Some(self.total),
            }
          }
          Ok(StreamProgress::Blocked) => StepOutcome::Blocked,
          Err(error) => {
            let cleanup = self.temp.discard();
            StepOutcome::Finished(TaskOutcome::Failed(format!("下载失败：{error}{cleanup}")))
          }
        }
      }
      DownloadPhase::Commit => {
        // 同目录 rename 的原子提交与失败清理都在策略里（ADR-002）
        match self.temp.commit(&self.local) {
          Ok(()) => StepOutcome::Finished(TaskOutcome::Completed(format!(
            "已下载 {} 字节到 {}",
            self.received,
            self.local.display()
          ))),
          Err(message) => StepOutcome::Finished(TaskOutcome::Failed(message)),
        }
      }
    }
  }
}

// ---------- 真实实现：包住 ssh2::Sftp 的非阻塞语义 ----------

/// 目录类操作在短超时内同步完成（一次网络往返量级，超时上限见 ssh 模块），
/// 流式读写遇 EAGAIN 返回 `Blocked`，由 pump 决定何时再来。
///
/// 拥有 SFTP subsystem 与当前打开的文件句柄：**整个会话只建一个实例**，
/// 句柄才能跨轮存活——每轮新建会把已打开的文件一起丢掉。
pub(crate) struct SshRemoteFs<'a> {
  session: &'a ssh2::Session,
  socket: RawSock,
  sftp: Option<ssh2::Sftp>,
  current: Option<ssh2::File>,
}

/// SFTP 协议层的 NO_SUCH_FILE 状态码（SSH_FX_NO_SUCH_FILE）。
const SFTP_NO_SUCH_FILE: i32 = 2;
impl<'a> SshRemoteFs<'a> {
  pub(crate) fn new(session: &'a ssh2::Session, socket: RawSock) -> Self {
    Self {
      session,
      socket,
      sftp: None,
      current: None,
    }
  }

  /// SFTP subsystem 的懒初始化；给请求-响应型目录命令用。
  pub(crate) fn sftp(&mut self) -> Result<&ssh2::Sftp, anyhow::Error> {
    if self.sftp.is_none() {
      self.sftp = Some(retry_brief(self.session, self.socket, "启动 SFTP 子系统", || {
        self.session.sftp()
      })?);
    }
    Ok(self.sftp.as_ref().expect("上一行刚完成初始化"))
  }

  /// trait 方法共用的就绪检查：subsystem 没起就先起。
  /// 只保证状态就绪、不外借引用，调用方随后用共享借用取 sftp，
  /// 避免可变借用横跨后续操作。
  fn ensure_ready(&mut self) -> Result<(), String> {
    if self.sftp.is_none() {
      self.sftp = Some(
        retry_brief(self.session, self.socket, "启动 SFTP 子系统", || {
          self.session.sftp()
        })
        .map_err(|error| format!("SFTP 子系统不可用：{error:#}"))?,
      );
    }
    Ok(())
  }

  /// 目录类操作的统一封装：EAGAIN → 等 socket → 重试，时限内完不成就失败。
  fn brief<T>(&self, operation: &str, action: impl FnMut() -> Result<T, ssh2::Error>) -> Result<T, String> {
    retry_brief(self.session, self.socket, operation, action).map_err(|error| format!("{error:#}"))
  }
}

impl RemoteFs for SshRemoteFs<'_> {
  fn stat(&mut self, path: &Path) -> Result<Option<RemoteStat>, String> {
    self.ensure_ready()?;
    let sftp = self.sftp.as_ref().expect("上一行刚完成初始化");
    // lstat：不跟随符号链接。删除树不能穿越链接；下载靠 open_read 的服务端跟随
    let stat = match retry_brief(self.session, self.socket, "读取远端元信息", || sftp.lstat(path)) {
      Ok(stat) => stat,
      Err(error) => {
        // retry_brief 用 anyhow 包装：先下转型回 ssh2::Error 才能看协议码
        let code = error.downcast_ref::<ssh2::Error>().map(ssh2::Error::code);
        match code {
          Some(ssh2::ErrorCode::SFTP(SFTP_NO_SUCH_FILE)) => return Ok(None),
          _ => return Err(format!("{error:#}")),
        }
      }
    };
    Ok(Some(RemoteStat {
      size: stat.size,
      is_dir: matches!(stat.file_type(), ssh2::FileType::Directory),
    }))
  }

  fn open_write_exclusive(&mut self, path: &Path) -> Result<(), String> {
    self.ensure_ready()?;
    let sftp = self.sftp.as_ref().expect("上一行刚完成初始化");
    let file = self.brief("打开远端临时文件", || {
      sftp.open_mode(
        path,
        OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUSIVE,
        0o644,
        ssh2::OpenType::File,
      )
    })?;
    self.current = Some(file);
    Ok(())
  }

  fn open_write_truncate(&mut self, path: &Path) -> Result<(), String> {
    self.ensure_ready()?;
    let sftp = self.sftp.as_ref().expect("上一行刚完成初始化");
    let file = self.brief("打开远端目标文件", || {
      sftp.open_mode(
        path,
        OpenFlags::WRITE | OpenFlags::TRUNCATE,
        0o644,
        ssh2::OpenType::File,
      )
    })?;
    self.current = Some(file);
    Ok(())
  }

  fn open_read(&mut self, path: &Path) -> Result<(), String> {
    self.ensure_ready()?;
    let sftp = self.sftp.as_ref().expect("上一行刚完成初始化");
    let file = self.brief("打开远端文件", || sftp.open(path))?;
    self.current = Some(file);
    Ok(())
  }

  fn write(&mut self, bytes: &[u8]) -> Result<StreamProgress, String> {
    let Some(file) = self.current.as_mut() else {
      return Err("远端文件没有打开".to_owned());
    };
    match file.write(bytes) {
      // 非阻塞下写 0 字节等价于「现在写不动」
      Ok(0) => Ok(StreamProgress::Blocked),
      Ok(count) => Ok(StreamProgress::Done(count)),
      // WouldBlock 必须原样上报给任务层：在这里原地重试会让 pump 卡死在
      // 步进里（命令与 shell IO 全部无法处理），stall 检测也因此永远收不到
      // Blocked 信号。让出后由 pump 按 1ms 节拍驱动重试。
      Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(StreamProgress::Blocked),
      Err(error) => Err(format!("写入远端失败：{error}")),
    }
  }

  fn read(&mut self, buffer: &mut [u8]) -> Result<StreamProgress, String> {
    let Some(file) = self.current.as_mut() else {
      return Err("远端文件没有打开".to_owned());
    };
    match file.read(buffer) {
      Ok(count) => Ok(StreamProgress::Done(count)),
      Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(StreamProgress::Blocked),
      Err(error) => Err(format!("读取远端失败：{error}")),
    }
  }

  fn finish(&mut self) -> Result<(), String> {
    if let Some(mut file) = self.current.take() {
      self.brief("刷写远端文件", || file.fsync())?;
    }
    Ok(())
  }

  fn abandon(&mut self) {
    self.current = None;
  }

  fn rename(&mut self, from: &Path, to: &Path) -> Result<(), String> {
    self.ensure_ready()?;
    let sftp = self.sftp.as_ref().expect("上一行刚完成初始化");
    // 显式空标志：不带 OVERWRITE，目标已存在必须报错（ADR-002）
    self.brief("提交远端文件", || {
      sftp.rename(from, to, Some(ssh2::RenameFlags::empty()))
    })
  }

  fn unlink(&mut self, path: &Path) -> Result<(), String> {
    self.ensure_ready()?;
    let sftp = self.sftp.as_ref().expect("上一行刚完成初始化");
    self.brief("删除远端文件", || sftp.unlink(path))
  }
}

#[cfg(test)]
mod tests {
  use std::collections::{HashMap, HashSet};
  use std::path::{Path, PathBuf};

  use super::{RemoteFs, RemoteStat, StepOutcome, StreamProgress, TransferTask};
  use crate::sftp::TaskOutcome;
  use crate::transport::sftp_temp::{LocalTempFile, RemoteTempFile};

  /// 内存桩：记录操作日志，可模拟写/读/清理失败与写阻塞；只需要单文件
  /// 上传/下载用到的操作面。
  struct StubFs {
    files: HashMap<PathBuf, Vec<u8>>,
    dirs: HashSet<PathBuf>,
    fail_writes: bool,
    fail_reads: bool,
    fail_unlink: bool,
    block_writes: usize,
    open: Option<OpenState>,
    log: Vec<String>,
  }

  struct OpenState {
    path: PathBuf,
    writable: bool,
    pos: usize,
  }

  impl StubFs {
    fn new() -> Self {
      let mut dirs = HashSet::new();
      dirs.insert(PathBuf::from("/"));
      Self {
        files: HashMap::new(),
        dirs,
        fail_writes: false,
        fail_reads: false,
        fail_unlink: false,
        block_writes: 0,
        open: None,
        log: Vec::new(),
      }
    }

    fn put_file(&mut self, path: &str, content: &[u8]) {
      self.files.insert(PathBuf::from(path), content.to_vec());
    }

    fn exists(&self, path: &Path) -> bool {
      self.files.contains_key(path) || self.dirs.contains(path)
    }
  }

  impl RemoteFs for StubFs {
    fn stat(&mut self, path: &Path) -> Result<Option<RemoteStat>, String> {
      if let Some(content) = self.files.get(path) {
        return Ok(Some(RemoteStat {
          size: Some(content.len() as u64),
          is_dir: false,
        }));
      }
      if self.dirs.contains(path) {
        return Ok(Some(RemoteStat {
          size: None,
          is_dir: true,
        }));
      }
      Ok(None)
    }

    fn open_write_exclusive(&mut self, path: &Path) -> Result<(), String> {
      if self.exists(path) {
        return Err(format!("{} 已存在", path.display()));
      }
      self.log.push(format!("exclusive-open {}", path.display()));
      self.open = Some(OpenState {
        path: path.to_path_buf(),
        writable: true,
        pos: 0,
      });
      Ok(())
    }

    fn open_write_truncate(&mut self, path: &Path) -> Result<(), String> {
      self.log.push(format!("truncate-open {}", path.display()));
      self.files.remove(path);
      self.open = Some(OpenState {
        path: path.to_path_buf(),
        writable: true,
        pos: 0,
      });
      Ok(())
    }

    fn open_read(&mut self, path: &Path) -> Result<(), String> {
      if !self.files.contains_key(path) {
        return Err(format!("{} 不存在", path.display()));
      }
      self.open = Some(OpenState {
        path: path.to_path_buf(),
        writable: false,
        pos: 0,
      });
      Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<StreamProgress, String> {
      let Some(open) = self.open.as_mut() else {
        return Err("没有打开的文件".to_owned());
      };
      if !open.writable {
        return Err("写端不可写".to_owned());
      }
      if self.fail_writes {
        return Err("写失败".to_owned());
      }
      if self.block_writes > 0 {
        self.block_writes -= 1;
        return Ok(StreamProgress::Blocked);
      }
      let entry = self.files.entry(open.path.clone()).or_default();
      entry.extend_from_slice(bytes);
      open.pos += bytes.len();
      Ok(StreamProgress::Done(bytes.len()))
    }

    fn read(&mut self, buffer: &mut [u8]) -> Result<StreamProgress, String> {
      let Some(open) = self.open.as_mut() else {
        return Err("没有打开的文件".to_owned());
      };
      if self.fail_reads {
        return Err("读失败".to_owned());
      }
      let Some(content) = self.files.get(&open.path) else {
        return Err("文件在读的过程中消失了".to_owned());
      };
      let end = (open.pos + buffer.len()).min(content.len());
      let count = end - open.pos;
      buffer[..count].copy_from_slice(&content[open.pos..end]);
      open.pos = end;
      Ok(StreamProgress::Done(count))
    }

    fn finish(&mut self) -> Result<(), String> {
      self.log.push("finish".to_owned());
      self.open = None;
      Ok(())
    }

    fn abandon(&mut self) {
      self.open = None;
    }

    fn rename(&mut self, from: &Path, to: &Path) -> Result<(), String> {
      if self.exists(to) {
        return Err(format!("{} 已存在", to.display()));
      }
      self.log.push(format!("rename {} -> {}", from.display(), to.display()));
      if let Some(content) = self.files.remove(from) {
        self.files.insert(to.to_path_buf(), content);
      }
      Ok(())
    }

    fn unlink(&mut self, path: &Path) -> Result<(), String> {
      if self.fail_unlink {
        return Err(format!("{} 删不掉", path.display()));
      }
      self
        .files
        .remove(path)
        .map(|_| ())
        .ok_or_else(|| format!("{} 不是文件", path.display()))
    }
  }

  fn run_to_finish(task: &mut TransferTask, fs: &mut StubFs, max_steps: usize) -> TaskOutcome {
    for _ in 0..max_steps {
      if let StepOutcome::Finished(outcome) = task.step(fs) {
        return outcome;
      }
    }
    panic!("任务在 {max_steps} 步内没有结束");
  }

  struct LocalFile {
    path: PathBuf,
  }

  impl LocalFile {
    fn with_content(label: &str, content: &[u8]) -> Self {
      let path = std::env::temp_dir().join(format!(
        "zhimaterm-transfer-{label}-{}-{}.tmp",
        std::process::id(),
        content.len()
      ));
      std::fs::write(&path, content).expect("写测试本地文件");
      Self { path }
    }
  }

  impl Drop for LocalFile {
    fn drop(&mut self) {
      let _ = std::fs::remove_file(&self.path);
    }
  }

  fn upload_temp_of(remote: &Path, id: crate::sftp::TaskId) -> PathBuf {
    RemoteTempFile::new(remote, "upload", id).temp_path().to_path_buf()
  }

  #[test]
  fn upload_of_a_fresh_file_commits_via_rename() {
    let mut fs = StubFs::new();
    let local = LocalFile::with_content("fresh", b"hello");
    let mut task = TransferTask::upload(1, local.path.clone(), PathBuf::from("/work/a.bin"), false);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
    assert!(matches!(outcome, TaskOutcome::Completed(_)), "{outcome:?}");
    assert_eq!(fs.files.get(&PathBuf::from("/work/a.bin")).unwrap(), b"hello");
    let temp = upload_temp_of(Path::new("/work/a.bin"), 1);
    assert!(!fs.exists(&temp), "提交后临时文件应已消失");
    assert!(
      fs.log.iter().any(|op| op.starts_with("rename /work/.a.bin.upload-")),
      "{:?}",
      fs.log
    );
  }

  #[test]
  fn upload_conflict_fails_without_touching_the_target() {
    let mut fs = StubFs::new();
    fs.put_file("/work/a.bin", b"old");
    let local = LocalFile::with_content("conflict", b"new");
    let mut task = TransferTask::upload(1, local.path.clone(), PathBuf::from("/work/a.bin"), false);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
    assert!(
      matches!(&outcome, TaskOutcome::Failed(text) if text.contains("已存在，未覆盖")),
      "{outcome:?}"
    );
    assert_eq!(fs.files.get(&PathBuf::from("/work/a.bin")).unwrap(), b"old");
  }

  #[test]
  fn confirmed_overwrite_writes_the_target_directly_without_temp_file() {
    let mut fs = StubFs::new();
    fs.put_file("/work/a.bin", b"old");
    let local = LocalFile::with_content("overwrite", b"new-content");
    let mut task = TransferTask::upload(1, local.path.clone(), PathBuf::from("/work/a.bin"), true);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
    assert!(
      matches!(&outcome, TaskOutcome::Completed(text) if text.contains("直接写入")),
      "{outcome:?}"
    );
    assert_eq!(fs.files.get(&PathBuf::from("/work/a.bin")).unwrap(), b"new-content");
    let temp = upload_temp_of(Path::new("/work/a.bin"), 1);
    assert!(!fs.exists(&temp), "直写不应产生临时文件");
    assert!(
      !fs.log.iter().any(|op| op.starts_with("rename")),
      "直写不 rename：{:?}",
      fs.log
    );
  }

  #[test]
  fn cancelling_an_upload_removes_its_temp_file() {
    let mut fs = StubFs::new();
    let local = LocalFile::with_content("cancel", b"hello");
    let mut task = TransferTask::upload(7, local.path.clone(), PathBuf::from("/work/a.bin"), false);
    // 推进到写临时文件已打开但未完成：阻塞写入让任务停在 Stream
    fs.block_writes = 1;
    assert!(matches!(
      task.step(&mut fs),
      StepOutcome::Blocked | StepOutcome::Progressed { .. }
    ));
    let temp = upload_temp_of(Path::new("/work/a.bin"), 7);
    // 多次推进到临时文件已存在后取消
    let mut saw_temp = false;
    for _ in 0..20 {
      match task.step(&mut fs) {
        StepOutcome::Blocked | StepOutcome::Progressed { .. } => {
          if fs.files.contains_key(&temp) {
            saw_temp = true;
            break;
          }
        }
        StepOutcome::Finished(outcome) => panic!("不应提前结束：{outcome:?}"),
      }
    }
    assert!(saw_temp, "应已在写临时文件");
    task.cancel();
    match task.step(&mut fs) {
      StepOutcome::Finished(TaskOutcome::Cancelled(_)) => {}
      other => panic!("取消应进入取消终态：{other:?}"),
    }
    assert!(!fs.exists(&temp), "取消应清理临时文件");
    assert!(!fs.exists(&PathBuf::from("/work/a.bin")), "取消不应提交目标");
  }

  #[test]
  fn blocked_writes_yield_and_resume_without_data_loss() {
    let mut fs = StubFs::new();
    fs.block_writes = 3;
    let local = LocalFile::with_content("blocked", b"hello");
    let mut task = TransferTask::upload(1, local.path.clone(), PathBuf::from("/work/a.bin"), false);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
    assert!(matches!(outcome, TaskOutcome::Completed(_)), "{outcome:?}");
    assert_eq!(fs.files.get(&PathBuf::from("/work/a.bin")).unwrap(), b"hello");
  }

  #[test]
  fn download_round_trip_and_conflict() {
    let mut fs = StubFs::new();
    fs.put_file("/work/remote.bin", b"payload");
    let local = LocalFile::with_content("download-target", b"");
    let target = local.path.clone();
    let _ = std::fs::remove_file(&target);
    let mut task = TransferTask::download(1, PathBuf::from("/work/remote.bin"), target.clone(), false);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
    assert!(matches!(outcome, TaskOutcome::Completed(_)), "{outcome:?}");
    assert_eq!(std::fs::read(&target).unwrap(), b"payload");

    // 冲突未确认覆盖即失败且不改目标
    std::fs::write(&target, b"keep").unwrap();
    let mut conflict = TransferTask::download(2, PathBuf::from("/work/remote.bin"), target.clone(), false);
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
    fs.fail_writes = true;
    fs.fail_unlink = true;
    let local = LocalFile::with_content("cleanup", b"hello");
    let mut task = TransferTask::upload(3, local.path.clone(), PathBuf::from("/work/a.bin"), false);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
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
    fs.fail_reads = true;
    let local = LocalTempFile::new(&PathBuf::from("/tmp/zhimaterm-never-used.bin"), "download", 42);
    let target = local.temp_path().to_path_buf();
    let _ = std::fs::remove_file(&target);
    let mut task = TransferTask::download(42, PathBuf::from("/work/remote.bin"), target.clone(), false);
    let outcome = run_to_finish(&mut task, &mut fs, 100);
    assert!(matches!(outcome, TaskOutcome::Failed(_)), "失败应进入终态：{outcome:?}");
    assert!(!target.exists(), "失败的本地临时文件应清理");
  }

  #[test]
  fn upload_timeout_failure_names_the_temp_path() {
    let mut fs = StubFs::new();
    let local = LocalFile::with_content("timeout", b"hello");
    let mut task = TransferTask::upload(9, local.path.clone(), PathBuf::from("/work/a.bin"), false);
    let outcome = task.timeout_failure(&mut fs);
    let TaskOutcome::Failed(text) = outcome else {
      panic!("应失败：{outcome:?}");
    };
    assert!(text.contains("连接无响应"), "{text}");
    assert!(text.contains("/work/.a.bin.upload-"), "{text}");
  }
}
