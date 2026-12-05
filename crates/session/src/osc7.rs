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

/// 解析 OSC 7 正文：标准 `file://` URL，也接受脚本直接发的绝对路径。
pub(crate) fn parse(body: &str) -> Option<PathBuf> {
  let body = body.trim();
  if body.is_empty() {
    return None;
  }
  let raw_path = if let Some(rest) = body.strip_prefix("file://") {
    // file:///C:/...（空 host）与 file://HOST/path（UNC）都兼容。
    let (host, path) = match rest.find('/') {
      Some(index) => (&rest[..index], &rest[index..]),
      None => ("", rest),
    };
    let decoded = percent_decode(path)?;
    if cfg!(windows) {
      if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        decoded.strip_prefix('/').unwrap_or(&decoded).replace('/', "\\")
      } else {
        format!("\\\\{host}{}", decoded.replace('/', "\\"))
      }
    } else {
      decoded
    }
  } else {
    percent_decode(body)?
  };

  if raw_path.chars().any(char::is_control) || raw_path.trim().is_empty() {
    return None;
  }
  let path = PathBuf::from(raw_path);
  path.is_absolute().then_some(path)
}

fn percent_decode(text: &str) -> Option<String> {
  let bytes = text.as_bytes();
  let mut output = Vec::with_capacity(bytes.len());
  let mut index = 0;
  while index < bytes.len() {
    if bytes[index] == b'%' {
      let high = hex_value(*bytes.get(index + 1)?)?;
      let low = hex_value(*bytes.get(index + 2)?)?;
      output.push((high << 4) | low);
      index += 3;
    } else {
      output.push(bytes[index]);
      index += 1;
    }
  }
  String::from_utf8(output).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
  match byte {
    b'0'..=b'9' => Some(byte - b'0'),
    b'a'..=b'f' => Some(byte - b'a' + 10),
    b'A'..=b'F' => Some(byte - b'A' + 10),
    _ => None,
  }
}

#[cfg(test)]
mod tests {
  use super::{new_scanner, parse, scan};

  #[test]
  fn parses_file_uris_and_plain_paths() {
    #[cfg(unix)]
    {
      assert_eq!(
        parse("file:///home/tester/my%20project"),
        Some(std::path::PathBuf::from("/home/tester/my project"))
      );
      assert_eq!(
        parse("/home/tester/plain"),
        Some(std::path::PathBuf::from("/home/tester/plain"))
      );
    }
    #[cfg(windows)]
    {
      assert_eq!(
        parse("file:///C:/Users/tester/my%20project"),
        Some(std::path::PathBuf::from(r"C:\Users\tester\my project"))
      );
      assert_eq!(
        parse(r"C:\Users\tester\plain"),
        Some(std::path::PathBuf::from(r"C:\Users\tester\plain"))
      );
    }
    assert_eq!(parse("relative/path"), None);
    assert_eq!(parse("file:///tmp/%00"), None);
  }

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
