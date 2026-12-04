//! OSC 7 当前目录上报（ADR-070）。
//!
//! PowerShell 的 `Set-Location` 不改进程 cwd；shell integration 在提示符前
//! 发 `ESC ] 7 ; file://... ST/BEL`。扫描器与 7577 一样按 read 分片工作，
//! 只把完整、可解析、存在的绝对目录交给 worker。OSC 7 本身没有鉴权，
//! 因此只在用户显式开启集成时才启用扫描，且只接受本地会话。

use std::path::PathBuf;

/// OSC 7 的起始字节。
const PREFIX: &[u8] = b"\x1b]7;";
/// 目录 URI 的上限：Windows 路径 + 百分号编码远小于此。
const MAX_REPORT_BYTES: usize = 4096;

pub struct Scan {
  pub bytes: Vec<u8>,
  pub cwds: Vec<PathBuf>,
}

#[derive(Default)]
pub struct Scanner {
  pending: Vec<u8>,
  discarding: bool,
}

impl Scanner {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn feed(&mut self, input: &[u8]) -> Scan {
    let mut bytes = Vec::with_capacity(input.len());
    let mut cwds = Vec::new();
    self.pending.extend_from_slice(input);

    loop {
      if self.discarding {
        if let Some((end, terminator_len)) = super::program_resume::find_terminator(&self.pending, 0) {
          self.pending.drain(..end + terminator_len);
          self.discarding = false;
          continue;
        }
        let keep = self.pending.last().copied().filter(|byte| *byte == 0x1b);
        self.pending.clear();
        if let Some(byte) = keep {
          self.pending.push(byte);
        }
        break;
      }

      match self.pending.windows(PREFIX.len()).position(|window| window == PREFIX) {
        Some(start) => {
          bytes.extend_from_slice(&self.pending[..start]);
          self.pending.drain(..start);
          match super::program_resume::find_terminator(&self.pending, PREFIX.len()) {
            Some((end, terminator_len)) => {
              let body = &self.pending[PREFIX.len()..end];
              if let Ok(body) = std::str::from_utf8(body)
                && let Some(cwd) = parse(body)
              {
                cwds.push(cwd);
              }
              self.pending.drain(..end + terminator_len);
            }
            None => {
              if self.pending.len() > MAX_REPORT_BYTES {
                self.pending.clear();
                self.discarding = true;
              }
              break;
            }
          }
        }
        None => {
          let keep = super::program_resume::longest_prefix_suffix(&self.pending, PREFIX);
          let split = self.pending.len() - keep;
          bytes.extend_from_slice(&self.pending[..split]);
          self.pending.drain(..split);
          break;
        }
      }
    }

    Scan { bytes, cwds }
  }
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
  use super::{Scanner, parse};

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
    let mut scanner = Scanner::new();
    let mut output = Vec::new();
    let mut cwds = Vec::new();
    for byte in report.as_bytes() {
      let scan = scanner.feed(std::slice::from_ref(byte));
      output.extend_from_slice(&scan.bytes);
      cwds.extend(scan.cwds);
    }
    assert!(output.is_empty(), "OSC 7 不能漏进 VT 核心");
    assert_eq!(cwds, [parse(body).unwrap()]);

    let scan = scanner.feed(b"before\x1b]7;file:///tmp\x07after");
    assert_eq!(scan.bytes, b"beforeafter");
    #[cfg(unix)]
    assert_eq!(scan.cwds, [std::path::PathBuf::from("/tmp")]);
    #[cfg(windows)]
    assert!(scan.cwds.is_empty(), "Windows 上 /tmp 不是可恢复的绝对目录");
  }

  #[test]
  fn overlong_reports_are_dropped_until_the_terminator() {
    let mut scanner = Scanner::new();
    let mut payload = b"\x1b]7;file:///".to_vec();
    payload.extend(std::iter::repeat_n(b'a', super::MAX_REPORT_BYTES + 10));
    let scan = scanner.feed(&payload);
    assert!(scan.bytes.is_empty());
    let scan = scanner.feed(b"\x07tail");
    assert_eq!(scan.bytes, b"tail");
  }
}
