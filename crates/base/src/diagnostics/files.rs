//! 诊断文件的命名与保留（ADR-068 §2 / §3）。
//!
//! 文件名带时间戳与 pid：每次运行一份，多开与跨进程互不覆盖；按文件名排序
//! 即按时间排序，清理不需要另读元数据。

use std::fs;
use std::path::Path;

use chrono::Local;

pub(super) const APP_PREFIX: &str = "app-";
pub(super) const PANIC_PREFIX: &str = "panic-";
pub(super) const KEEP_PER_KIND: usize = 20;

fn timestamp_stem() -> String {
  let now = Local::now();
  format!(
    "{}-{}-{:03}",
    now.format("%Y%m%d-%H%M%S"),
    std::process::id(),
    now.timestamp_subsec_millis()
  )
}

/// 一份诊断文件的名字：`<前缀><yyyyMMdd-HHmmss>-<pid>-<毫秒>.log`。
pub(super) fn file_name(prefix: &str) -> String {
  format!("{prefix}{}.log", timestamp_stem())
}

/// 启动时清理：app 与 panic 各保留最近 `KEEP_PER_KIND` 份。
pub(super) fn prune(dir: &Path) {
  prune_kind(dir, APP_PREFIX);
  prune_kind(dir, PANIC_PREFIX);
}

pub(super) fn prune_kind(dir: &Path, prefix: &str) {
  let Ok(entries) = fs::read_dir(dir) else {
    return;
  };
  let mut names: Vec<(String, std::path::PathBuf)> = entries
    .flatten()
    .filter_map(|entry| {
      let name = entry.file_name().into_string().ok()?;
      if name.starts_with(prefix) && name.ends_with(".log") {
        Some((name, entry.path()))
      } else {
        None
      }
    })
    .collect();
  names.sort_by(|a, b| b.0.cmp(&a.0));
  for (_, path) in names.into_iter().skip(KEEP_PER_KIND) {
    let _ = fs::remove_file(path);
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::diagnostics::temp_dir;

  #[test]
  fn prune_keeps_the_newest_files_per_kind() {
    let dir = temp_dir("prune");
    for index in 0..(KEEP_PER_KIND + 5) {
      fs::write(dir.join(format!("{APP_PREFIX}20260101-0000{index:02}-1-000.log")), b"x").expect("write app log");
      fs::write(
        dir.join(format!("{PANIC_PREFIX}20260101-0000{index:02}-1-000.log")),
        b"x",
      )
      .expect("write panic log");
      // 同前缀的其它扩展名不归保留策略管
      fs::write(dir.join(format!("{APP_PREFIX}{index}.txt")), b"x").expect("write foreign file");
    }
    prune(&dir);
    let count = |suffix: &str| {
      fs::read_dir(&dir)
        .expect("read dir")
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(suffix))
        .count()
    };
    assert_eq!(count(".log") / 2, KEEP_PER_KIND);
    assert_eq!(count(".txt"), KEEP_PER_KIND + 5, "非日志文件不动");
    assert!(!dir.join(format!("{APP_PREFIX}20260101-000000-1-000.log")).exists());
    assert!(dir.join(format!("{APP_PREFIX}20260101-000024-1-000.log")).exists());
    let _ = fs::remove_dir_all(&dir);
  }

  #[test]
  fn file_names_carry_the_time_and_pid() {
    let name = file_name(APP_PREFIX);
    assert!(name.starts_with("app-") && name.ends_with(".log"), "{name}");
    assert!(name.contains(&format!("-{}-", std::process::id())), "{name}");
  }
}
