//! 传输任务与临时文件策略共用的内存远端桩。
//!
//! 只存在于测试：`RemoteFs` 是 11 个方法的完整操作面，每个场景实际只用其中两三个。
//! 若每处测试各自实现一遍接口（哪怕只是 `self.0.xxx(..)` 转发），加一个方法就要改
//! 三份桩；这里只写一份，失败注入用开关表达。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::sftp::RemotePath;
use crate::transport::sftp_task::{RemoteFs, RemoteStat};

/// 可注入失败的内存远端：默认全部成功，需要时打开某一处失败。
pub(crate) struct StubFs {
  files: HashMap<RemotePath, Vec<u8>>,
  dirs: HashSet<RemotePath>,
  open: Option<OpenState>,
  /// 远端操作日志：断言「打开/提交/清理的顺序」。
  pub(crate) log: Vec<String>,
  /// 写入永远成功（默认）或直接失败。
  pub(crate) write_fails: bool,
  /// 读取直接失败。
  pub(crate) read_fails: bool,
  /// 删除临时文件失败（验证清理失败必须带路径）。
  pub(crate) unlink_fails: bool,
  /// 提交 rename 失败（验证失败路径的清理）。
  pub(crate) rename_fails: bool,
}

struct OpenState {
  path: RemotePath,
  writable: bool,
  pos: usize,
}

impl StubFs {
  pub(crate) fn new() -> Self {
    let mut dirs = HashSet::new();
    dirs.insert(RemotePath::from("/"));
    Self {
      files: HashMap::new(),
      dirs,
      open: None,
      log: Vec::new(),
      write_fails: false,
      read_fails: false,
      unlink_fails: false,
      rename_fails: false,
    }
  }

  pub(crate) fn put_file(&mut self, path: &str, content: &[u8]) {
    self.files.insert(RemotePath::from(path), content.to_vec());
  }

  pub(crate) fn exists(&self, path: &RemotePath) -> bool {
    self.files.contains_key(path) || self.dirs.contains(path)
  }

  pub(crate) fn content_of(&self, path: &RemotePath) -> Option<&Vec<u8>> {
    self.files.get(path)
  }

  /// 日志里是否有以某前缀开头的操作（断言提交走 rename、清理走 unlink 等）。
  pub(crate) fn did(&self, prefix: &str) -> bool {
    self.log.iter().any(|op| op.starts_with(prefix))
  }
}

impl RemoteFs for StubFs {
  async fn stat(&mut self, path: &RemotePath) -> Result<Option<RemoteStat>, String> {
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

  async fn open_write_exclusive(&mut self, path: &RemotePath) -> Result<(), String> {
    if self.exists(path) {
      return Err(format!("{path} 已存在"));
    }
    self.log.push(format!("exclusive-open {path}"));
    // 真正的创建在打开时就发生了：空文件也应留下一个空条目
    self.files.insert(path.clone(), Vec::new());
    self.open = Some(OpenState {
      path: path.clone(),
      writable: true,
      pos: 0,
    });
    Ok(())
  }

  async fn open_write_truncate(&mut self, path: &RemotePath) -> Result<(), String> {
    self.log.push(format!("truncate-open {path}"));
    self.files.insert(path.clone(), Vec::new());
    self.open = Some(OpenState {
      path: path.clone(),
      writable: true,
      pos: 0,
    });
    Ok(())
  }

  async fn open_read(&mut self, path: &RemotePath) -> Result<(), String> {
    if !self.files.contains_key(path) {
      return Err(format!("{path} 不存在"));
    }
    self.open = Some(OpenState {
      path: path.clone(),
      writable: false,
      pos: 0,
    });
    Ok(())
  }

  async fn write(&mut self, bytes: &[u8]) -> Result<usize, String> {
    if self.write_fails {
      return Err("写失败".to_owned());
    }
    let Some(open) = self.open.as_mut() else {
      return Err("没有打开的文件".to_owned());
    };
    if !open.writable {
      return Err("写端不可写".to_owned());
    }
    let entry = self.files.entry(open.path.clone()).or_default();
    entry.extend_from_slice(bytes);
    open.pos += bytes.len();
    Ok(bytes.len())
  }

  async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, String> {
    if self.read_fails {
      return Err("读失败".to_owned());
    }
    let Some(open) = self.open.as_mut() else {
      return Err("没有打开的文件".to_owned());
    };
    let Some(content) = self.files.get(&open.path) else {
      return Err("文件在读的过程中消失了".to_owned());
    };
    let end = (open.pos + buffer.len()).min(content.len());
    let count = end - open.pos;
    buffer[..count].copy_from_slice(&content[open.pos..end]);
    open.pos = end;
    Ok(count)
  }

  async fn finish(&mut self) -> Result<(), String> {
    self.log.push("finish".to_owned());
    self.open = None;
    Ok(())
  }

  fn abandon(&mut self) {
    self.open = None;
  }

  async fn rename(&mut self, from: &RemotePath, to: &RemotePath) -> Result<(), String> {
    self.log.push(format!("rename {from} -> {to}"));
    if self.rename_fails || self.exists(to) {
      return Err(format!("{to} 已存在"));
    }
    if let Some(content) = self.files.remove(from) {
      self.files.insert(to.clone(), content);
    }
    Ok(())
  }

  async fn unlink(&mut self, path: &RemotePath) -> Result<(), String> {
    self.log.push(format!("unlink {path}"));
    if self.unlink_fails {
      return Err("删不掉".to_owned());
    }
    self
      .files
      .remove(path)
      .map(|_| ())
      .ok_or_else(|| format!("{path} 不是文件"))
  }
}

/// 已写入本地测试文件、退出时自动删掉的临时路径。
pub(crate) struct LocalFile {
  pub(crate) path: PathBuf,
}

impl LocalFile {
  pub(crate) fn with_content(label: &str, content: &[u8]) -> Self {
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

/// 当前线程上的单线程运行时，供测试 `block_on`。
pub(crate) fn block_on<F: std::future::Future>(future: F) -> F::Output {
  tokio::runtime::Builder::new_current_thread()
    .enable_time()
    .build()
    .unwrap()
    .block_on(future)
}
