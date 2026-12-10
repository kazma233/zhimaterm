//! 字节数与速率的展示格式化：纯函数，零依赖。
//!
//! 两个口径并存是刻意的（GPUI 基线如此，ADR-073 对齐时沿用）：
//! - `human_bytes` / `human_rate`：KB 风格标签，监控指标（CPU/MEM/DISK/NET）
//!   与 WSL 磁盘占用用；
//! - `file_size`：KiB 风格标签，与多数文件管理器一致，SFTP 文件列表用。
//!
//! 不要在调用点自行换算——口径只在这一个模块维护。

/// 按 1024 进位缩放并给出档位下标。两个口径共用同一实现。
fn scaled_1024(mut value: f64, unit_count: usize) -> (f64, usize) {
  let mut unit = 0;
  while value >= 1024.0 && unit + 1 < unit_count {
    value /= 1024.0;
    unit += 1;
  }
  (value, unit)
}

/// 字节数的紧凑展示：按 1024 进位，B 档取整，以上保留一位小数。
pub fn human_bytes(bytes: u64) -> String {
  const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
  let (value, unit) = scaled_1024(bytes as f64, UNITS.len());
  if unit == 0 {
    format!("{bytes} B")
  } else {
    format!("{value:.1} {}", UNITS[unit])
  }
}

/// 速率的紧凑展示：口径与 [`human_bytes`] 一致，尾部带 /s；负值按 0 处理。
pub fn human_rate(bytes_per_sec: f64) -> String {
  const UNITS: [&str; 6] = ["B/s", "KB/s", "MB/s", "GB/s", "TB/s", "PB/s"];
  let (value, unit) = scaled_1024(bytes_per_sec.max(0.0), UNITS.len());
  if unit == 0 {
    format!("{value:.0} {}", UNITS[unit])
  } else {
    format!("{value:.1} {}", UNITS[unit])
  }
}

/// 文件大小的 KiB 风格展示（SFTP 列表/传输提示）：档位到 TiB。
pub fn file_size(bytes: u64) -> String {
  const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
  let (value, unit) = scaled_1024(bytes as f64, UNITS.len());
  if unit == 0 {
    format!("{bytes} B")
  } else {
    format!("{value:.1} {}", UNITS[unit])
  }
}

#[cfg(test)]
mod tests {
  use super::{file_size, human_bytes, human_rate};

  #[test]
  fn bytes_scale_by_1024_with_one_decimal() {
    assert_eq!(human_bytes(0), "0 B");
    assert_eq!(human_bytes(512), "512 B");
    assert_eq!(human_bytes(1024), "1.0 KB");
    assert_eq!(human_bytes(1536), "1.5 KB");
    assert_eq!(human_bytes(5 * 1024 * 1024 * 1024), "5.0 GB");
  }

  #[test]
  fn rates_carry_the_per_second_suffix() {
    assert_eq!(human_rate(0.0), "0 B/s");
    assert_eq!(human_rate(340.0 * 1024.0), "340.0 KB/s");
    assert_eq!(human_rate(-5.0), "0 B/s");
  }

  #[test]
  fn file_size_uses_kib_labels_up_to_tib() {
    assert_eq!(file_size(0), "0 B");
    assert_eq!(file_size(512), "512 B");
    assert_eq!(file_size(2048), "2.0 KiB");
    assert_eq!(file_size(5 * 1024 * 1024), "5.0 MiB");
    assert_eq!(file_size(1024_u64.pow(4)), "1.0 TiB");
  }
}
