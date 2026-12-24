//! SFTP 错误的用户可读文案。
//!
//! `russh_sftp::client::error::Error` 的 `Display` 是「状态码: 服务端消息」，而
//! OpenSSH 的 sftp-server 常把消息设成与状态码同名的英文（`Failure: Failure`）：
//! 直接给用户看既重复又没有信息量。这里按状态码的协议语义翻成原因短语；
//! `Failure` 是协议里没有更细分类的笼统拒绝，由调用方按操作补一句最可能的原因。
//!
//! 返回的是原因短语（不含「xxx失败：」的动作前缀），由调用方按场景拼接。

use std::io;

use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::StatusCode;

/// 协议错误 → 原因短语。`failure_hint` 只在状态码为 `Failure` 时追加进括号。
pub(crate) fn describe(error: &SftpError, failure_hint: &str) -> String {
  match error {
    SftpError::Status(status) => status_reason(status.status_code, failure_hint, &status.error_message),
    SftpError::IO(message) => format!("连接读写失败：{message}"),
    SftpError::Timeout => "远端响应超时".to_owned(),
    SftpError::Limited(message) => format!("超出服务端限制：{message}"),
    SftpError::UnexpectedPacket => "服务端返回了意外的数据包".to_owned(),
    SftpError::UnexpectedBehavior(message) => format!("服务端响应异常：{message}"),
  }
}

/// `io::Error` → 原因短语。`russh-sftp` 的 `File` 读写把协议错误包进 `io::Error`：
/// 有的路径保留整个错误（可 downcast），有的只留下服务端消息文本。
pub(crate) fn describe_io(error: &io::Error, failure_hint: &str) -> String {
  if let Some(inner) = error.get_ref().and_then(|inner| inner.downcast_ref::<SftpError>()) {
    return describe(inner, failure_hint);
  }
  let message = error.to_string();
  if let Some(code) = status_code_from_message(&message) {
    return status_reason(code, failure_hint, "");
  }
  match error.kind() {
    io::ErrorKind::TimedOut => "远端响应超时".to_owned(),
    io::ErrorKind::ConnectionReset
    | io::ErrorKind::ConnectionAborted
    | io::ErrorKind::BrokenPipe
    | io::ErrorKind::NotConnected => "连接已断开".to_owned(),
    _ => message,
  }
}

fn status_reason(code: StatusCode, failure_hint: &str, server_message: &str) -> String {
  let base = match code {
    StatusCode::Ok => "服务端返回了成功状态",
    StatusCode::Eof => "服务端提前结束响应",
    StatusCode::NoSuchFile => "远端路径不存在",
    StatusCode::PermissionDenied => "没有权限",
    StatusCode::Failure => "服务端拒绝操作",
    StatusCode::BadMessage => "服务端无法解析请求",
    StatusCode::NoConnection => "连接已断开",
    StatusCode::ConnectionLost => "连接已断开",
    StatusCode::OpUnsupported => "服务端不支持该操作",
  };
  let mut details: Vec<&str> = Vec::new();
  if code == StatusCode::Failure && !failure_hint.is_empty() {
    details.push(failure_hint);
  }
  let canonical = code.to_string();
  let message = server_message.trim();
  if !message.is_empty() && !message.eq_ignore_ascii_case(&canonical) {
    details.push(message);
  }
  if details.is_empty() {
    base.to_owned()
  } else {
    format!("{base}（{}）", details.join("；"))
  }
}

fn status_code_from_message(message: &str) -> Option<StatusCode> {
  let message = message.trim();
  const CODES: [StatusCode; 9] = [
    StatusCode::Ok,
    StatusCode::Eof,
    StatusCode::NoSuchFile,
    StatusCode::PermissionDenied,
    StatusCode::Failure,
    StatusCode::BadMessage,
    StatusCode::NoConnection,
    StatusCode::ConnectionLost,
    StatusCode::OpUnsupported,
  ];
  CODES
    .into_iter()
    .find(|code| code.to_string().eq_ignore_ascii_case(message))
}

#[cfg(test)]
mod tests {
  use std::io;

  use russh_sftp::client::error::Error as SftpError;
  use russh_sftp::protocol::{Status, StatusCode};

  use super::{describe, describe_io};

  fn status(code: StatusCode, message: &str) -> SftpError {
    SftpError::Status(Status {
      id: 1,
      status_code: code,
      error_message: message.to_owned(),
      language_tag: String::new(),
    })
  }

  /// 状态码归成中文原因；`Failure` 的操作提示只在 `Failure` 时出现。
  #[test]
  fn status_codes_read_as_chinese_reasons() {
    assert_eq!(
      describe(&status(StatusCode::NoSuchFile, "No such file"), ""),
      "远端路径不存在"
    );
    assert_eq!(
      describe(&status(StatusCode::PermissionDenied, "Permission denied"), ""),
      "没有权限"
    );
    assert_eq!(
      describe(&status(StatusCode::OpUnsupported, "Operation unsupported"), ""),
      "服务端不支持该操作"
    );
    assert_eq!(
      describe(&status(StatusCode::Failure, "Failure"), "目录非空或没有权限"),
      "服务端拒绝操作（目录非空或没有权限）"
    );
    // 其他状态码不吃 Failure 的提示
    assert_eq!(
      describe(&status(StatusCode::NoSuchFile, "No such file"), "目录非空或没有权限"),
      "远端路径不存在"
    );
  }

  /// OpenSSH 的 `Failure: Failure` 不会原样泄漏；服务端自定义说明才保留。
  #[test]
  fn duplicate_server_message_is_not_repeated() {
    assert_eq!(describe(&status(StatusCode::Failure, "Failure"), ""), "服务端拒绝操作");
    assert_eq!(
      describe(&status(StatusCode::Failure, "Disk full"), ""),
      "服务端拒绝操作（Disk full）"
    );
  }

  /// File 的 io::Error 两条包装路径都归到同一套原因短语。
  #[test]
  fn io_errors_unwrap_protocol_status() {
    let wrapped: io::Error = status(StatusCode::PermissionDenied, "Permission denied").into();
    assert_eq!(describe_io(&wrapped, ""), "没有权限");
    // russh-sftp 有些路径只保留 error_message 文本
    let message_only = io::Error::other("Failure");
    assert_eq!(
      describe_io(&message_only, "可能没有写入权限或空间不足"),
      "服务端拒绝操作（可能没有写入权限或空间不足）"
    );
    assert_eq!(describe_io(&io::Error::other("Disk full"), ""), "Disk full");
  }
}
