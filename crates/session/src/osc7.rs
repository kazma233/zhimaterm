//! OSC 7 当前目录上报（ADR-070）。
//!
//! PowerShell 的 `Set-Location` 不改进程 cwd；shell integration 在提示符前
//! 发 `ESC ] 7 ; file://... ST/BEL`。扫描走通用骨架（`osc`），跨 read 分片，
//! 只把完整、可解析的绝对目录交给 worker（目录是否仍存在由接收端判断）。
//! OSC 7 本身没有鉴权，因此只在该集成未被用户关闭（默认开启）且是本地
//! 会话（含 WSL）时才启用扫描。

use std::path::PathBuf;

/// OSC 7 的起始字节。
const PREFIX: &[u8] = b"\x1b]7;";
/// 目录 URI 的上限：Windows 路径 + 百分号编码远小于此。
const MAX_REPORT_BYTES: usize = 4096;

/// 本协议的扫描器：通用骨架（`osc`）配 OSC 7 的前缀与长度上限。
pub(crate) fn new_scanner() -> super::osc::OscScanner {
  super::osc::OscScanner::new(PREFIX, MAX_REPORT_BYTES)
}

/// 扫一段输出：剥掉 OSC 7，返回可交给 VT 核心的字节与各条上报解析出的
/// 绝对目录。解析不了的正文（相对路径、坏的百分号编码）直接丢弃。
pub(crate) fn scan(scanner: &mut super::osc::OscScanner, bytes: &[u8]) -> (Vec<u8>, Vec<PathBuf>) {
  let scan = scanner.feed(bytes);
  let cwds = scan.bodies.iter().filter_map(|body| parse(body)).collect();
  (scan.bytes, cwds)
}

/// 解析 OSC 7 正文：实现归 `zhimaterm_base::cwd_uri`（与 ghostty 核心的 PWD 上报
/// 共用一份），这里只留入口名。
pub(crate) fn parse(body: &str) -> Option<PathBuf> {
  zhimaterm_base::cwd_uri::parse_cwd_uri(body)
}

#[cfg(test)]
mod tests {
  use super::{new_scanner, parse, scan};

  #[test]
  fn scanner_strips_split_reports_and_keeps_other_bytes() {
    #[cfg(unix)]
    let body = "file:///home/tester/project";
    #[cfg(windows)]
    let body = "file:///C:/Users/tester/project";
    let report = format!("\x1b]7;{body}\x1b\\");
    let mut scanner = new_scanner();
    let mut output = Vec::new();
    let mut cwds = Vec::new();
    for byte in report.as_bytes() {
      let (bytes, found) = scan(&mut scanner, std::slice::from_ref(byte));
      output.extend_from_slice(&bytes);
      cwds.extend(found);
    }
    assert!(output.is_empty(), "OSC 7 不能漏进 VT 核心");
    assert_eq!(cwds, [parse(body).unwrap()]);

    let (bytes, cwds) = scan(&mut scanner, b"before\x1b]7;file:///tmp\x07after");
    assert_eq!(bytes, b"beforeafter");
    #[cfg(unix)]
    assert_eq!(cwds, [std::path::PathBuf::from("/tmp")]);
    #[cfg(windows)]
    assert!(cwds.is_empty(), "Windows 上 /tmp 不是可恢复的绝对目录");
  }

  #[test]
  fn overlong_reports_are_dropped_until_the_terminator() {
    let mut scanner = new_scanner();
    let mut payload = b"\x1b]7;file:///".to_vec();
    payload.extend(std::iter::repeat_n(b'a', super::MAX_REPORT_BYTES + 10));
    let (bytes, _) = scan(&mut scanner, &payload);
    assert!(bytes.is_empty());
    let (bytes, _) = scan(&mut scanner, b"\x07tail");
    assert_eq!(bytes, b"tail");
  }
}
