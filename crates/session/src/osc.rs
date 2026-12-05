//! OSC 序列的增量扫描骨架，OSC 7577（ADR-069）与 OSC 7（ADR-070）共用。
//!
//! 两者都在输出进 VT 核心之前把本协议的序列整条剥掉：序列是旁路信号，
//! 不参与网格渲染。骨架只管「按前缀找到一条完整序列并取回正文」，正文的
//! 语义（验 MAC、解析目录）归各协议自己。扫描必须跨 read 分片工作，且只
//! 把确定不属于目标序列的字节交给核心：未知 OSC 由核心静默忽略，但半截
//! 序列不能当正文显示。

/// 一次 feed 的产物：可交给 VT 核心的字节 + 各条完整序列的正文（已验 UTF-8）。
pub(crate) struct OscScan {
  pub bytes: Vec<u8>,
  pub bodies: Vec<String>,
}

/// 跨 read 分片的扫描器，按构造时给定的前缀识别目标序列。
pub(crate) struct OscScanner {
  prefix: &'static [u8],
  /// 一条序列（含前缀与结尾）的上限：超过按不可解析丢弃到下一个终止符。
  max_bytes: usize,
  pending: Vec<u8>,
  /// 已判定超长、正在丢弃到下一个终止符：避免把半截序列当正文交给核心。
  discarding: bool,
}

impl OscScanner {
  pub(crate) fn new(prefix: &'static [u8], max_bytes: usize) -> Self {
    Self {
      prefix,
      max_bytes,
      pending: Vec::new(),
      discarding: false,
    }
  }

  pub(crate) fn feed(&mut self, input: &[u8]) -> OscScan {
    let mut bytes = Vec::with_capacity(input.len());
    let mut bodies = Vec::new();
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

      match find_prefix(&self.pending, self.prefix) {
        Some(start) => {
          bytes.extend_from_slice(&self.pending[..start]);
          self.pending.drain(..start);
          match find_terminator(&self.pending, self.prefix.len()) {
            Some((end, terminator_len)) => {
              let body = &self.pending[self.prefix.len()..end];
              if let Ok(body) = std::str::from_utf8(body) {
                bodies.push(body.to_owned());
              }
              self.pending.drain(..end + terminator_len);
            }
            None => {
              if self.pending.len() > self.max_bytes {
                self.pending.clear();
                self.discarding = true;
              }
              break;
            }
          }
        }
        None => {
          // 没有完整前缀：只保留可能是前缀开头的后缀，其余原样放行。
          let keep = longest_prefix_suffix(&self.pending, self.prefix);
          let split = self.pending.len() - keep;
          bytes.extend_from_slice(&self.pending[..split]);
          self.pending.drain(..split);
          break;
        }
      }
    }

    OscScan { bytes, bodies }
  }
}

/// 找到下一个完整前缀；返回其起始下标。
fn find_prefix(bytes: &[u8], prefix: &[u8]) -> Option<usize> {
  bytes.windows(prefix.len()).position(|window| window == prefix)
}

/// 找到 OSC 终止符 BEL 或 ST；`from` 之后开始找。返回（终止符起点，长度）。
fn find_terminator(bytes: &[u8], from: usize) -> Option<(usize, usize)> {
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
fn longest_prefix_suffix(bytes: &[u8], prefix: &[u8]) -> usize {
  let limit = bytes.len().min(prefix.len());
  (1..=limit)
    .rev()
    .find(|length| bytes[bytes.len() - length..] == prefix[..*length])
    .unwrap_or(0)
}
