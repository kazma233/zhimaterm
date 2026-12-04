//! OSC 7577 Program Resume Protocol（ADR-069）的增量扫描与校验。
//!
//! 该序列由前台程序自己发出，声明"重启后用什么 argv/cwd 恢复我"。终端
//! 不解析、也不信任原始输出：先按 token 验 MAC，再校验时间、pid、argv 与
//! cwd。扫描器必须在任意 read 分片处工作，并且只把非 7577 的字节交给 VT
//! 核心——未知 OSC 由核心静默忽略，但部分序列不能当正文显示。

use std::collections::HashSet;
use std::path::PathBuf;

use base64::Engine;
use sha2::{Digest, Sha256};

/// OSC 7577 的起始字节（含 OSC introducer）。
const PREFIX: &[u8] = b"\x1b]7577;";
/// 规范要求终端至少接受 2048 字节（含前缀与结尾）；超过按不可解析丢弃。
const MAX_REPORT_BYTES: usize = 2048;
/// 时间窗：规范建议 60 秒，超出窗口的录屏重放不应生效。
const TIME_WINDOW_SECS: u64 = 60;
/// 参数个数上限（规范最低要求 64）。
const MAX_ARGV: usize = 64;

/// 每个 PTY 一条新的 7577 token：256 位随机数编码成 43 个 URL-safe 字符，
/// 落在规范要求的 22–64 字符内。token 只进 PTY 首个进程的环境，不落盘。
pub(crate) fn new_token() -> String {
  let mut bytes = [0u8; 32];
  getrandom::fill(&mut bytes).expect("系统 CSPRNG 应可用");
  base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// 一次 feed 的产物：可交给 VT 核心的字节 + 完整报告正文（含 mac）。
pub struct Scan {
  pub bytes: Vec<u8>,
  pub reports: Vec<String>,
}

/// 跨 read 分片的 7577 扫描器。
#[derive(Default)]
pub struct Scanner {
  pending: Vec<u8>,
  /// 已判定超长、正在丢弃到下一个终止符：避免把半截序列当正文交给核心。
  discarding: bool,
}

impl Scanner {
  pub fn new() -> Self {
    Self::default()
  }

  pub fn feed(&mut self, input: &[u8]) -> Scan {
    let mut bytes = Vec::with_capacity(input.len());
    let mut reports = Vec::new();
    self.pending.extend_from_slice(input);

    loop {
      if self.discarding {
        if let Some((end, terminator_len)) = find_terminator(&self.pending, 0) {
          self.pending.drain(..end + terminator_len);
          self.discarding = false;
          continue;
        }
        // 保留末尾的 ESC：它可能是分片切开的两字节 ST 开头。
        let keep = self.pending.last().copied().filter(|byte| *byte == 0x1b);
        self.pending.clear();
        if let Some(byte) = keep {
          self.pending.push(byte);
        }
        break;
      }

      match find_prefix(&self.pending) {
        Some(start) => {
          bytes.extend_from_slice(&self.pending[..start]);
          self.pending.drain(..start);
          match find_terminator(&self.pending, PREFIX.len()) {
            Some((end, terminator_len)) => {
              let body = &self.pending[PREFIX.len()..end];
              if let Ok(body) = std::str::from_utf8(body) {
                reports.push(body.to_owned());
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
          // 没有完整前缀：只保留可能是 PREFIX 前缀的后缀，其余原样放行。
          let keep = longest_prefix_suffix(&self.pending, PREFIX);
          let split = self.pending.len() - keep;
          bytes.extend_from_slice(&self.pending[..split]);
          self.pending.drain(..split);
          break;
        }
      }
    }

    Scan { bytes, reports }
  }
}

/// 找到下一个完整前缀；返回其起始下标。
fn find_prefix(bytes: &[u8]) -> Option<usize> {
  bytes.windows(PREFIX.len()).position(|window| window == PREFIX)
}

/// 找到 OSC 终止符 BEL 或 ST；`from` 之后开始找。返回（终止符起点，长度）。
pub(crate) fn find_terminator(bytes: &[u8], from: usize) -> Option<(usize, usize)> {
  let mut index = from;
  while index < bytes.len() {
    match bytes[index] {
      0x07 => return Some((index, 1)),
      0x1b if bytes.get(index + 1) == Some(&b'\\') => return Some((index, 2)),
      _ => index += 1,
    }
  }
  None
}

/// `bytes` 的后缀里最长的一段，同时是 `prefix` 的前缀。
pub(crate) fn longest_prefix_suffix(bytes: &[u8], prefix: &[u8]) -> usize {
  let limit = bytes.len().min(prefix.len());
  (1..=limit)
    .rev()
    .find(|length| bytes[bytes.len() - length..] == prefix[..*length])
    .unwrap_or(0)
}

/// 校验并解析一条原始报告（正文含 `:mac=...`）。
///
/// 调用方必须先有 token；失败按"忽略"处理，不触碰已有记录。只有 MAC 与
/// 时间都通过后才会继续解析字段（规范要求先验 MAC）。
pub fn verify(body: &str, token: &str, now: u64) -> Result<VerifiedReport, ReportError> {
  let (prefix, mac) = body.rsplit_once(":mac=").ok_or(ReportError::MissingMac)?;
  if mac.len() != 64 || !mac.bytes().all(|byte| byte.is_ascii_hexdigit()) {
    return Err(ReportError::BadMac);
  }
  let expected = Sha256::digest(format!("{prefix}:{token}").as_bytes());
  let expected = hex::encode(expected);
  if !constant_time_eq(expected.as_bytes(), mac.as_bytes()) {
    return Err(ReportError::BadMac);
  }

  let mut pairs = Vec::new();
  let mut seen = HashSet::new();
  for pair in prefix.split(':') {
    let (key, value) = pair.split_once('=').ok_or(ReportError::Malformed)?;
    if key.is_empty() || value.is_empty() && key != "argv" {
      return Err(ReportError::Malformed);
    }
    if !key.bytes().all(|byte| byte.is_ascii_lowercase()) || !seen.insert(key) {
      return Err(ReportError::Malformed);
    }
    pairs.push((key, value));
  }

  let mut pid = None;
  let mut time = None;
  let mut argv = None;
  let mut cwd = None;
  let mut clear = false;
  let mut need = None;
  for (key, value) in pairs {
    match key {
      "pid" => pid = Some(value.parse::<u32>().map_err(|_| ReportError::Malformed)?),
      "time" => time = Some(value.parse::<u64>().map_err(|_| ReportError::Malformed)?),
      "argv" => argv = Some(value),
      "cwd" => cwd = Some(value),
      "clear" => clear = value == "1",
      "need" => need = Some(value),
      // 未知键按规范忽略；need 会显式拒绝不认识的扩展。
      _ => {}
    }
  }

  let pid = pid.filter(|pid| *pid > 0).ok_or(ReportError::Malformed)?;
  let time = time.ok_or(ReportError::Malformed)?;
  if now.abs_diff(time) > TIME_WINDOW_SECS {
    return Err(ReportError::Stale);
  }
  if need.is_some() {
    return Err(ReportError::Unsupported);
  }
  if clear == argv.is_some() {
    return Err(ReportError::Malformed);
  }
  if clear {
    return Ok(VerifiedReport {
      pid,
      time,
      action: ReportAction::Clear,
    });
  }

  let raw = argv.unwrap_or_default();
  let mut args = Vec::new();
  for part in raw.split(',') {
    let decoded = decode_base64(part)?;
    let text = String::from_utf8(decoded).map_err(|_| ReportError::Malformed)?;
    if text.chars().any(char::is_control) {
      return Err(ReportError::Malformed);
    }
    args.push(text);
  }
  if args.is_empty() || args.len() > MAX_ARGV {
    return Err(ReportError::Malformed);
  }
  if args[0].is_empty() || args[0].starts_with('-') {
    return Err(ReportError::Malformed);
  }
  let first = std::path::Path::new(&args[0]);
  if !is_absolute_path(first) && (args[0].contains('/') || args[0].contains('\\')) {
    return Err(ReportError::Malformed);
  }

  let cwd = match cwd {
    Some(raw) => {
      let decoded = decode_base64(raw)?;
      let text = String::from_utf8(decoded).map_err(|_| ReportError::Malformed)?;
      if text.chars().any(char::is_control) {
        return Err(ReportError::Malformed);
      }
      let path = PathBuf::from(text);
      if !is_absolute_path(&path) {
        return Err(ReportError::Malformed);
      }
      Some(path)
    }
    None => None,
  };

  Ok(VerifiedReport {
    pid,
    time,
    action: ReportAction::Set { argv: args, cwd },
  })
}

/// 解析出的报告动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReportAction {
  Set { argv: Vec<String>, cwd: Option<PathBuf> },
  Clear,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedReport {
  pub pid: u32,
  pub time: u64,
  pub action: ReportAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportError {
  MissingMac,
  BadMac,
  Stale,
  Malformed,
  Unsupported,
}

/// 跨平台绝对路径判定：7577 是 POSIX 风格协议，测试向量与远端报告可能是
/// `/home/...`；Windows 上 `Path::is_absolute` 不认没有盘符的根路径。
pub(crate) fn is_absolute_path(path: &std::path::Path) -> bool {
  path.is_absolute() || (cfg!(windows) && path.has_root())
}

fn decode_base64(value: &str) -> Result<Vec<u8>, ReportError> {
  let padded = base64::engine::general_purpose::STANDARD.decode(value);
  let unpadded = base64::engine::general_purpose::STANDARD_NO_PAD.decode(value);
  padded.or(unpadded).map_err(|_| ReportError::Malformed)
}

/// 固定长度比较，避免把 MAC 校验写成按字节提前返回（规范只要求 SHA-256，
/// 不要求恒定时间；这里只是不主动引入时序侧信道）。
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
  left.len() == right.len() && left.iter().zip(right).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
  use super::*;

  const TOKEN: &str = "dummy-token-replace-me";
  const NOW: u64 = 1_795_543_200;
  const NVIM: &str = "pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b";
  const LAZYGIT: &str = "pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1";

  #[test]
  fn spec_vectors_verify_and_decode() {
    let report = verify(NVIM, TOKEN, NOW).expect("Neovim 测试向量");
    assert_eq!(report.pid, 74877);
    assert_eq!(report.time, NOW);
    let ReportAction::Set { argv, cwd } = report.action else {
      panic!("应为恢复命令");
    };
    assert_eq!(argv, ["nvim", "-S", "/home/user/.local/state/nvim/sessions/8f2c1d.vim"]);
    assert_eq!(cwd, None);

    let report = verify(LAZYGIT, TOKEN, NOW).expect("lazygit 测试向量");
    let ReportAction::Set { argv, cwd } = report.action else {
      panic!("应为恢复命令");
    };
    assert_eq!(argv, ["lazygit"]);
    assert_eq!(cwd.as_deref(), Some(std::path::Path::new("/home/user/src/project")));
  }

  #[test]
  fn bad_mac_and_stale_time_are_ignored() {
    assert_eq!(
      verify(&NVIM.replace("9dbb99", "000000"), TOKEN, NOW),
      Err(ReportError::BadMac)
    );
    assert_eq!(verify(NVIM, TOKEN, NOW + TIME_WINDOW_SECS + 1), Err(ReportError::Stale));
    assert_eq!(verify(NVIM, "other-token", NOW), Err(ReportError::BadMac));
  }

  #[test]
  fn malformed_and_unsupported_reports_are_rejected() {
    assert_eq!(
      verify("pid=1:time=1:argv=aGk=", TOKEN, NOW),
      Err(ReportError::MissingMac)
    );
    // MAC 非最后
    assert_eq!(
      verify(
        "pid=1:mac=0000000000000000000000000000000000000000000000000000000000000000:time=1",
        TOKEN,
        NOW
      ),
      Err(ReportError::BadMac)
    );
    // 相对 cwd / 空的 argv 首项：用真实 mac 生成后再验
    for body in [
      "pid=1:time=1795543200:argv=:cwd=cmVsYXRpdmU=",
      "pid=1:time=1795543200:argv=:cwd=L3RtcA==",
      "pid=1:time=1795543200:argv=LS1mb28=:cwd=L3RtcA==",
      "pid=1:time=1795543200:clear=1:argv=aGk=",
    ] {
      let signed = sign(body, TOKEN);
      assert!(
        matches!(
          verify(&signed, TOKEN, NOW),
          Err(ReportError::Malformed) | Err(ReportError::Unsupported)
        ),
        "{body} 应被拒绝"
      );
    }
  }

  #[test]
  fn scanner_strips_split_reports_and_preserves_other_bytes() {
    let report = format!("\x1b]7577;{NVIM}\x1b\\");
    let mut scanner = Scanner::new();
    let mut output = Vec::new();
    let mut bodies = Vec::new();
    for byte in report.as_bytes() {
      let scan = scanner.feed(std::slice::from_ref(byte));
      output.extend_from_slice(&scan.bytes);
      bodies.extend(scan.reports);
    }
    assert!(output.is_empty(), "7577 的每个分片都不能漏到 VT 核心");
    assert_eq!(bodies, [NVIM]);

    let mut scanner = Scanner::new();
    let scan = scanner.feed(b"before\x1b]7577;pid=1\x07after");
    assert_eq!(scan.bytes, b"beforeafter");
    assert_eq!(scan.reports, ["pid=1"]);
  }

  #[test]
  fn scanner_keeps_partial_prefix_and_drops_overlong_sequences() {
    let mut scanner = Scanner::new();
    let scan = scanner.feed(b"x\x1b]75");
    assert_eq!(scan.bytes, b"x");
    let scan = scanner.feed(b"77;");
    assert!(scan.bytes.is_empty());
    assert!(scan.reports.is_empty());

    let mut scanner = Scanner::new();
    let scan = scanner.feed(b"x\x1b]7577;");
    assert_eq!(scan.bytes, b"x");
    let overlong = vec![b'a'; MAX_REPORT_BYTES + 10];
    let scan = scanner.feed(&overlong);
    assert!(scan.bytes.is_empty());
    let scan = scanner.feed(b"\x07tail");
    assert_eq!(scan.bytes, b"tail");
  }

  fn sign(body: &str, token: &str) -> String {
    let mac = hex::encode(Sha256::digest(format!("{body}:{token}").as_bytes()));
    format!("{body}:mac={mac}")
  }
}
