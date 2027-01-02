//! 字节数与速率的展示格式化：纯函数，零依赖。

fn scaled_1024(mut value: f64, unit_count: usize) -> (f64, usize) {
  let mut unit = 0;
  while value >= 1024.0 && unit + 1 < unit_count {
    value /= 1024.0;
    unit += 1;
  }
  (value, unit)
}

/// 字节数的紧凑展示。
pub fn human_bytes(bytes: u64) -> String {
  const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
  let (value, unit) = scaled_1024(bytes as f64, UNITS.len());
  if unit == 0 {
    format!("{bytes} B")
  } else {
    format!("{value:.1} {}", UNITS[unit])
  }
}

/// 速率的紧凑展示。
pub fn human_rate(bytes_per_sec: f64) -> String {
  const UNITS: [&str; 6] = ["B/s", "KB/s", "MB/s", "GB/s", "TB/s", "PB/s"];
  let (value, unit) = scaled_1024(bytes_per_sec.max(0.0), UNITS.len());
  if unit == 0 {
    format!("{value:.0} {}", UNITS[unit])
  } else {
    format!("{value:.1} {}", UNITS[unit])
  }
}

/// 文件大小的 KiB 风格展示。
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
  fn formats_bytes_rates_and_file_sizes() {
    assert_eq!(human_bytes(0), "0 B");
    assert_eq!(human_bytes(1536), "1.5 KB");
    assert_eq!(human_rate(0.0), "0 B/s");
    assert_eq!(human_rate(340.0 * 1024.0), "340.0 KB/s");
    assert_eq!(file_size(2048), "2.0 KiB");
    assert_eq!(file_size(5 * 1024 * 1024), "5.0 MiB");
  }
}
