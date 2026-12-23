//! 传输临时文件策略（ADR-002，GLOSSARY「传输临时文件」）：目标同目录临时名 →
//! 写临时 → 原子提交（远端 rename / 本地同目录 rename）→ 失败与取消清理
//!（清理失败的终态文案必须带临时文件路径）。
//!
//! 远端轴只服务新文件上传（确认覆盖已改为直写目标，ADR-076）；本地轴服务
//! 单文件下载。两个任务状态机（sftp_task.rs）只声明阶段与流，不各自展开规则。

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::sftp::{TaskId, remote_join};

use super::sftp_task::RemoteFs;

/// 目标同目录下的临时文件名：点前缀 + 进程与任务标识，避免跨会话重名。
fn temp_name_of(path: &Path, label: &str, id: TaskId) -> String {
  let name = path
    .file_name()
    .map(|name| name.to_string_lossy().into_owned())
    .unwrap_or_default();
  format!(".{name}.{label}-{}-{id}.tmp", std::process::id())
}

/// 目标的父目录；没有父目录（如根）时给 `.`，相对路径语义下即当前目录。
fn parent_dir_of(path: &Path) -> PathBuf {
  path
    .parent()
    .filter(|parent| !parent.as_os_str().is_empty())
    .map(Path::to_path_buf)
    .unwrap_or_else(|| PathBuf::from("."))
}

/// 远端临时文件：临时名 + 不覆盖 rename 提交 + 清理带路径文案。
pub(crate) struct RemoteTempFile {
  temp: PathBuf,
}

impl RemoteTempFile {
  pub(crate) fn new(target: &Path, label: &str, id: TaskId) -> Self {
    Self {
      temp: remote_join(&parent_dir_of(target), &temp_name_of(target, label, id)),
    }
  }

  /// 临时文件路径（超时终态需要带出可能残留的路径；临时名契约由测试断言）。
  pub(crate) fn temp_path(&self) -> &Path {
    &self.temp
  }

  /// 打开临时文件供写入：已存在即失败（防撞）。
  pub(crate) fn begin(&mut self, fs: &mut dyn RemoteFs) -> Result<(), String> {
    fs.open_write_exclusive(&self.temp)
      .map_err(|error| format!("上传失败：写远端临时文件 {}：{error}", self.temp.display()))
  }

  /// 提交：刷盘后不覆盖 rename 到目标；失败路径已尽力清理临时文件，
  /// Err 文案自带清理提示。
  pub(crate) fn commit(&mut self, fs: &mut dyn RemoteFs, target: &Path) -> Result<(), String> {
    if let Err(error) = fs.finish() {
      let cleanup = self.discard(fs);
      return Err(format!("上传失败：{error}{cleanup}"));
    }
    match fs.rename(&self.temp, target) {
      Ok(()) => Ok(()),
      Err(error) => {
        let cleanup = self.discard(fs);
        Err(format!("上传失败：提交 {} 失败：{error}{cleanup}", target.display()))
      }
    }
  }

  /// 清理本次临时文件；返回拼进终态的提示（ADR-002：清理失败必须带路径）。
  pub(crate) fn discard(&mut self, fs: &mut dyn RemoteFs) -> String {
    self.unlink_temp(fs)
  }

  /// 尽力删除临时文件；失败时返回要拼进终态的提示。
  fn unlink_temp(&mut self, fs: &mut dyn RemoteFs) -> String {
    match fs.unlink(&self.temp) {
      Ok(()) => String::new(),
      Err(_) => format!("；临时文件未能删除：{}", self.temp.display()),
    }
  }
}

/// 本地临时文件：同目录临时名 + 刷盘后同目录 rename 原子替换；句柄归它管，
/// 清理先关句柄再删（NotFound 容忍），清理失败带路径文案。
pub(crate) struct LocalTempFile {
  sink: Option<std::fs::File>,
  temp: PathBuf,
}

impl LocalTempFile {
  pub(crate) fn new(target: &Path, label: &str, id: TaskId) -> Self {
    Self {
      sink: None,
      temp: parent_dir_of(target).join(temp_name_of(target, label, id)),
    }
  }

  /// 本地临时文件路径（测试断言临时名契约）。
  #[cfg(test)]
  pub(crate) fn temp_path(&self) -> &Path {
    &self.temp
  }

  /// 创建本地临时文件。
  pub(crate) fn create(&mut self) -> Result<(), String> {
    std::fs::File::create(&self.temp)
      .map(|file| {
        self.sink = Some(file);
      })
      .map_err(|error| format!("下载失败：写不了本地临时文件 {}：{error}", self.temp.display()))
  }

  /// 写入一段已收到的内容；出错即清理并给出完整终态文案（ADR-002：
  /// 传输失败必须尝试清理）。
  pub(crate) fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
    let written = match self.sink.as_mut() {
      Some(sink) => sink.write_all(bytes),
      None => return Err("下载失败：本地临时文件已不可写".to_owned()),
    };
    written.map_err(|error| {
      let cleanup = self.discard();
      format!("下载失败：写入本地临时文件出错：{error}{cleanup}")
    })
  }

  /// 提交：刷盘后同目录 rename（macOS/Linux 上是原子替换；同一目录不存在
  /// 跨卷问题）。失败路径已尽力清理，Err 文案自带清理提示。
  pub(crate) fn commit(&mut self, target: &Path) -> Result<(), String> {
    let sync = self
      .sink
      .take()
      .map(|file| file.sync_all())
      .unwrap_or_else(|| Err(std::io::Error::other("临时文件已不可用")));
    if let Err(error) = sync {
      let cleanup = self.discard();
      return Err(format!("下载失败：刷盘失败：{error}{cleanup}"));
    }
    std::fs::rename(&self.temp, target).map_err(|error| {
      let cleanup = self.discard();
      format!("下载失败：提交 {} 失败：{error}{cleanup}", target.display())
    })
  }

  /// 关闭句柄并尽力删除临时文件；返回拼进终态的提示。NotFound 容忍：
  /// 清理成功与从未创建同形（取消可能发生在创建之前）。
  pub(crate) fn discard(&mut self) -> String {
    self.sink = None;
    match std::fs::remove_file(&self.temp) {
      Ok(()) => String::new(),
      Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
      Err(_) => format!("；本地临时文件未能删除：{}", self.temp.display()),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::{LocalTempFile, RemoteTempFile};
  use crate::transport::sftp_task::{RemoteFs, RemoteStat, StreamProgress};

  use std::path::{Path, PathBuf};

  struct MiniFs {
    log: Vec<String>,
    rename_fails: bool,
  }

  impl MiniFs {
    fn new() -> Self {
      Self {
        log: Vec::new(),
        rename_fails: false,
      }
    }
  }

  impl RemoteFs for MiniFs {
    fn stat(&mut self, _path: &Path) -> Result<Option<RemoteStat>, String> {
      Ok(None)
    }
    fn open_write_exclusive(&mut self, path: &Path) -> Result<(), String> {
      self.log.push(format!("exclusive-open {}", path.display()));
      Ok(())
    }
    fn open_write_truncate(&mut self, path: &Path) -> Result<(), String> {
      self.log.push(format!("truncate-open {}", path.display()));
      Ok(())
    }
    fn open_read(&mut self, _path: &Path) -> Result<(), String> {
      Ok(())
    }
    fn write(&mut self, _bytes: &[u8]) -> Result<StreamProgress, String> {
      Ok(StreamProgress::Done(0))
    }
    fn read(&mut self, _buffer: &mut [u8]) -> Result<StreamProgress, String> {
      Ok(StreamProgress::Done(0))
    }
    fn finish(&mut self) -> Result<(), String> {
      self.log.push("finish".to_owned());
      Ok(())
    }
    fn abandon(&mut self) {}
    fn rename(&mut self, from: &Path, to: &Path) -> Result<(), String> {
      self.log.push(format!("rename {} -> {}", from.display(), to.display()));
      if self.rename_fails {
        Err("目标已存在".to_owned())
      } else {
        Ok(())
      }
    }
    fn unlink(&mut self, path: &Path) -> Result<(), String> {
      self.log.push(format!("unlink {}", path.display()));
      Ok(())
    }
  }

  #[test]
  fn fresh_upload_commits_via_no_overwrite_rename() {
    let mut fs = MiniFs::new();
    let mut temp = RemoteTempFile::new(&PathBuf::from("/work/a.bin"), "upload", 1);
    temp.begin(&mut fs).unwrap();
    temp.commit(&mut fs, &PathBuf::from("/work/a.bin")).unwrap();
    assert!(
      fs.log.iter().any(|op| op == "rename /work/.a.bin.upload-")
        || fs.log.iter().any(|op| op.starts_with("rename /work/.a.bin.upload-")),
      "应走临时文件 rename 提交：{:?}",
      fs.log
    );
  }

  #[test]
  fn failed_commit_cleans_the_remote_temp_file() {
    let mut fs = MiniFs::new();
    fs.rename_fails = true;
    let mut temp = RemoteTempFile::new(&PathBuf::from("/work/a.bin"), "upload", 1);
    temp.begin(&mut fs).unwrap();
    let error = temp.commit(&mut fs, &PathBuf::from("/work/a.bin")).unwrap_err();
    assert!(error.contains("目标已存在"), "{error}");
    assert!(
      fs.log.iter().any(|op| op.starts_with("unlink /work/.a.bin.upload-")),
      "失败应清理临时文件：{:?}",
      fs.log
    );
  }

  /// 未创建就清理（取消发生在 create 之前）与 NotFound 同形：空文案。
  #[test]
  fn local_discard_tolerates_a_missing_temp_file() {
    let target = std::env::temp_dir().join(format!("zhimaterm-sftp-temp-{}-missing.bin", std::process::id()));
    let mut temp = LocalTempFile::new(&target, "download", 1);
    assert_eq!(temp.discard(), "");
    assert_eq!(temp.write(b"x").unwrap_err(), "下载失败：本地临时文件已不可写");
  }
}
