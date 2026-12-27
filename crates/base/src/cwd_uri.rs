//! 当前目录 URI（OSC 7 的 `file://…`）解析：ADR-070 的 shell 集成与
//! ADR-078 的核心 PWD 上报共用同一份解析——两处分叉时曾出现「非空
//! host 一个当 UNC、一个直接丢」这类口径差异。
//!
//! 接受标准 `file://` URL，也接受脚本或核心直接给出的绝对路径；相对
//! 路径、含控制字符或坏的百分号编码一律拒绝（调用方拿到 None 就当没
//! 收到上报）。Windows 上 `file:///C:/…` 折成盘符路径，非空 host 当 UNC。

use std::path::PathBuf;

/// 解析 OSC 7 正文或核心记录的 PWD。
pub fn parse_cwd_uri(body: &str) -> Option<PathBuf> {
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
  use super::parse_cwd_uri;

  #[test]
  fn parses_file_uris_and_plain_paths() {
    #[cfg(unix)]
    {
      assert_eq!(
        parse_cwd_uri("file:///home/tester/my%20project"),
        Some(std::path::PathBuf::from("/home/tester/my project"))
      );
      assert_eq!(
        parse_cwd_uri("/home/tester/plain"),
        Some(std::path::PathBuf::from("/home/tester/plain"))
      );
    }
    #[cfg(windows)]
    {
      assert_eq!(
        parse_cwd_uri("file:///C:/Users/tester/my%20project"),
        Some(std::path::PathBuf::from(r"C:\Users\tester\my project"))
      );
      assert_eq!(
        parse_cwd_uri(r"C:\Users\tester\plain"),
        Some(std::path::PathBuf::from(r"C:\Users\tester\plain"))
      );
      // 非空 host 是 UNC，不是丢弃
      assert_eq!(
        parse_cwd_uri("file://server/share/dir"),
        Some(std::path::PathBuf::from(r"\\server\share\dir"))
      );
    }
    assert_eq!(parse_cwd_uri("relative/path"), None);
    assert_eq!(parse_cwd_uri("file:///tmp/%00"), None);
    // 坏的百分号编码整条拒绝，不原样放行
    assert_eq!(parse_cwd_uri("file:///tmp/%zz"), None);
    assert_eq!(parse_cwd_uri(""), None);
  }
}
