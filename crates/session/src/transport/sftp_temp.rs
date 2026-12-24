//! 传输临时文件策略（ADR-002，GLOSSARY「传输临时文件」）：目标同目录临时名 →
//! 写临时 → 原子提交（远端 rename / 本地同目录 rename）→ 失败与取消清理
//!（清理失败的终态文案必须带临时文件路径）。
//!
//! 远端轴只服务新文件上传（确认覆盖已改为直写目标，ADR-076）；本地轴服务
//! 单文件下载。两个任务状态机（sftp_task.rs）只声明阶段与流，不各自展开规则。

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::sftp::{RemotePath, TaskId};

use super::sftp_task::RemoteFs;

/// 目标同目录下的临时文件名：点前缀 + 进程与任务标识，避免跨会话重名。
fn temp_name_of(name: &[u8], label: &str, id: TaskId) -> Vec<u8> {
  let mut temp = Vec::with_capacity(name.len() + label.len() + 16);
  temp.push(b'.');
  temp.extend_from_slice(name);
  temp.push(b'.');
  temp.extend_from_slice(label.as_bytes());
  temp.push(b'-');
  temp.extend_from_slice(std::process::id().to_string().as_bytes());
  temp.push(b'-');
  temp.extend_from_slice(id.to_string().as_bytes());
  temp.extend_from_slice(b".tmp");
  temp
}

/// 本地路径上的临时名（下载轴）：本地名字可能是任意平台上合法的名字，走 `OsString`。
fn local_temp_name_of(path: &Path, label: &str, id: TaskId) -> std::ffi::OsString {
  let name = path.file_name().unwrap_or_default();
  let mut temp = std::ffi::OsString::from(".");
  temp.push(name);
  temp.push(format!(".{label}-{}-{id}.tmp", std::process::id()));
  temp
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
  temp: RemotePath,
}

impl RemoteTempFile {
  pub(crate) fn new(target: &RemotePath, label: &str, id: TaskId) -> Self {
    // 目标的父目录按远端 POSIX 语义取；根没有父目录时退化到 `/`
    let parent = target.parent().unwrap_or_else(|| RemotePath::from("/"));
    let name = target.file_name().unwrap_or(b"");
    Self {
      temp: parent.join(temp_name_of(name, label, id)),
    }
  }

  /// 临时文件路径（超时终态需要带出可能残留的路径；临时名契约由测试断言）。
  pub(crate) fn temp_path(&self) -> &RemotePath {
    &self.temp
  }

  /// 打开临时文件供写入：已存在即失败（防撞）。
  pub(crate) async fn begin<FS: RemoteFs>(&mut self, fs: &mut FS) -> Result<(), String> {
    fs.open_write_exclusive(&self.temp)
      .await
      .map_err(|error| format!("上传失败：写远端临时文件 {}：{error}", self.temp))
  }

  /// 提交：刷盘后不覆盖 rename 到目标；失败路径已尽力清理临时文件，
  /// Err 文案自带清理提示。
  pub(crate) async fn commit<FS: RemoteFs>(&mut self, fs: &mut FS, target: &RemotePath) -> Result<(), String> {
    if let Err(error) = fs.finish().await {
      let cleanup = self.discard(fs).await;
      return Err(format!("上传失败：{error}{cleanup}"));
    }
    match fs.rename(&self.temp, target).await {
      Ok(()) => Ok(()),
      Err(error) => {
        let cleanup = self.discard(fs).await;
        Err(format!("上传失败：提交 {target} 失败：{error}{cleanup}"))
      }
    }
  }

  /// 清理本次临时文件；返回拼进终态的提示（ADR-002：清理失败必须带路径）。
  pub(crate) async fn discard<FS: RemoteFs>(&mut self, fs: &mut FS) -> String {
    match fs.unlink(&self.temp).await {
      Ok(()) => String::new(),
      Err(_) => format!("；临时文件未能删除：{}", self.temp),
    }
  }
}

/// 本地临时文件：同目录临时名 + 刷盘后同目录 rename 原子替换；句柄归它管，
/// 清理先关句柄再删（NotFound 容忍），清理失败带路径文案。
///
/// 本地读写走 std（分块上限 256 KiB，落在页缓存上，与迁移前同一行为）：
/// 这不是远端等待，跑在 pump 线程上的代价与旧实现相同。
pub(crate) struct LocalTempFile {
  sink: Option<std::fs::File>,
  temp: PathBuf,
}

impl LocalTempFile {
  pub(crate) fn new(target: &Path, label: &str, id: TaskId) -> Self {
    Self {
      sink: None,
      temp: parent_dir_of(target).join(local_temp_name_of(target, label, id)),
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
  use std::path::{Path, PathBuf};

  use super::{LocalTempFile, RemoteTempFile};
  use crate::sftp::RemotePath;
  use crate::transport::test_stub::{StubFs, block_on};

  #[test]
  fn fresh_upload_commits_via_no_overwrite_rename() {
    block_on(async {
      let mut fs = StubFs::new();
      let target = RemotePath::from("/work/a.bin");
      let mut temp = RemoteTempFile::new(&target, "upload", 1);
      temp.begin(&mut fs).await.unwrap();
      temp.commit(&mut fs, &target).await.unwrap();
      assert!(fs.did("rename /work/.a.bin.upload-"), "{:?}", fs.log);
    });
  }

  #[test]
  fn failed_commit_cleans_the_remote_temp_file() {
    block_on(async {
      let mut fs = StubFs::new();
      fs.rename_fails = true;
      let target = RemotePath::from("/work/a.bin");
      let mut temp = RemoteTempFile::new(&target, "upload", 1);
      temp.begin(&mut fs).await.unwrap();
      let error = temp.commit(&mut fs, &target).await.unwrap_err();
      assert!(error.contains("已存在"), "{error}");
      assert!(
        fs.did("unlink /work/.a.bin.upload-"),
        "失败应清理临时文件：{:?}",
        fs.log
      );
    });
  }

  /// 远端临时名保留目标名的原始字节：非 UTF-8 的名字不能被换成替换字符，
  /// 否则清理时会去删一个不存在的路径。
  #[test]
  fn remote_temp_names_keep_non_utf8_bytes() {
    let target = RemotePath::from("/work").join(b"caf\xe9.bin");
    let temp = RemoteTempFile::new(&target, "upload", 3);
    let path = temp.temp_path().as_bytes();
    assert!(
      path.starts_with(b"/work/.caf\xe9.bin.upload-"),
      "{:?}",
      String::from_utf8_lossy(path)
    );
    assert!(path.ends_with(b".tmp"));
  }

  /// 未创建就清理（取消发生在 create 之前）与 NotFound 同形：空文案。
  #[test]
  fn local_discard_tolerates_a_missing_temp_file() {
    let target = std::env::temp_dir().join(format!("zhimaterm-sftp-temp-{}-missing.bin", std::process::id()));
    let mut temp = LocalTempFile::new(&target, "download", 1);
    assert_eq!(temp.discard(), "");
    assert_eq!(temp.write(b"x").unwrap_err(), "下载失败：本地临时文件已不可写");
  }

  /// 本地临时名与目标的本地路径同目录（rename 不跨卷）。
  #[test]
  fn local_temp_file_lives_next_to_the_target() {
    let target = PathBuf::from("/work/out.bin");
    let temp = LocalTempFile::new(&target, "download", 7);
    let path: &Path = temp.temp_path();
    assert_eq!(path.parent(), Some(Path::new("/work")));
    let name = path.file_name().unwrap().to_string_lossy();
    assert!(name.starts_with(".out.bin.download-"), "{name}");
    assert!(name.ends_with("-7.tmp"), "{name}");
  }
}
