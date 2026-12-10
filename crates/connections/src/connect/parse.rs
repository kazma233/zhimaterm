//! 连接表单的文本解析：目标串（`[user@]host[:port]`）与 `~` 展开。
//! 纯函数，不接触表单与 UI。

use std::path::PathBuf;

/// 目标三字段里哪一个没过校验。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetPart {
  Host,
  Port,
  User,
}

/// 主机字段里粘贴进来的目标串拆成三段：`[user@]host[:port]`。
#[derive(Debug, PartialEq, Eq)]
pub struct Destination {
  pub user: Option<String>,
  pub host: String,
  pub port: Option<u16>,
}

/// 跳板目标框的规则：`主机[:端口]`，不带用户名。校验与提交共用这一份——
/// `user@` 不静默并入「跳板用户」，直接指过去让用户自己定。
pub fn split_jump_target(input: &str) -> Result<Destination, String> {
  let destination = split_destination(input)?;
  if destination.user.is_some() {
    return Err("不要带用户名：请把 @ 前的内容填到「跳板用户」字段".into());
  }
  Ok(destination)
}

/// 纯拆分：把 `[user@]host[:port]` 解析成三段。
/// 没有可拆的内容时 user/port 为 None，host 原样（去首尾空白）。
pub fn split_destination(input: &str) -> Result<Destination, String> {
  let trimmed = input.trim();
  if trimmed.is_empty() {
    return Err("请填写主机".into());
  }

  let (user, rest) = match trimmed.rsplit_once('@') {
    Some((user, host)) => {
      let user = user.trim();
      if user.is_empty() {
        return Err("「@」前没有用户名：填上用户名，或删掉这个 @".into());
      }
      let host = host.trim();
      if host.is_empty() {
        return Err("请填写主机".into());
      }
      (Some(user.to_owned()), host)
    }
    None => (None, trimmed),
  };

  // 方括号形式写 IPv6 的端口；冒号恰好一个才按 `host:port` 拆。
  let (host, port_text) = if let Some(inner) = rest.strip_prefix('[') {
    match inner.split_once(']') {
      Some((address, tail)) => {
        let port = tail.strip_prefix(':').map(str::trim).filter(|port| !port.is_empty());
        (address.trim().to_owned(), port.map(str::to_owned))
      }
      None => (rest.to_owned(), None),
    }
  } else if rest.matches(':').count() == 1 {
    match rest.rsplit_once(':') {
      Some((address, tail)) => (address.trim().to_owned(), Some(tail.trim().to_owned())),
      None => (rest.to_owned(), None),
    }
  } else {
    (rest.to_owned(), None)
  };

  if host.is_empty() {
    return Err("请填写主机".into());
  }
  let port = match port_text {
    Some(text) => {
      let port: u16 = text.parse().map_err(|_| format!("端口不是 1-65535 的数字：{text}"))?;
      if port == 0 {
        return Err("端口不能为 0".into());
      }
      Some(port)
    }
    None => None,
  };

  Ok(Destination { user, host, port })
}

/// 解析「主机 / 端口 / 用户」三个字段。
pub fn parse_target(host: &str, port: &str, user: &str) -> Result<(String, u16, String), (TargetPart, String)> {
  let host = host.trim();
  if host.is_empty() {
    return Err((TargetPart::Host, "请填写主机".into()));
  }
  if host.contains('@') {
    return Err((
      TargetPart::Host,
      "主机里不要带用户名：请把 @ 前的内容填到「用户」字段".into(),
    ));
  }

  let port_text = port.trim();
  let port_text = if port_text.is_empty() { "22" } else { port_text };
  let port: u16 = port_text
    .parse()
    .map_err(|_| (TargetPart::Port, format!("端口不是 1-65535 的数字：{port_text}")))?;
  if port == 0 {
    return Err((TargetPart::Port, "端口不能为 0".into()));
  }

  let user = user.trim();
  if user.is_empty() {
    return Err((TargetPart::User, "请填写用户名".into()));
  }
  Ok((host.to_owned(), port, user.to_owned()))
}

/// 展开时把一个值并入目标字段的结果。
#[derive(Debug, PartialEq, Eq)]
pub enum MergeOutcome {
  /// 目标字段为空：填入
  Fill,
  /// 目标字段已有相同的值：不必动
  Unchanged,
  /// 目标字段已有不同的值：报错，不静默取舍
  Conflict,
}

/// 主机粘贴串里的用户名/端口并入现有字段时的裁决。
pub fn merge_field(existing: &str, incoming: &str) -> MergeOutcome {
  let existing = existing.trim();
  if existing.is_empty() {
    MergeOutcome::Fill
  } else if existing == incoming.trim() {
    MergeOutcome::Unchanged
  } else {
    MergeOutcome::Conflict
  }
}

/// 展开开头的 `~`：用户按习惯写路径，应用不去猜 shell 的展开规则。
pub fn expand_home(path: &str) -> PathBuf {
  let Some(rest) = path.strip_prefix("~/") else {
    return PathBuf::from(path);
  };
  match zhimaterm_base::config_paths::home_dir() {
    Some(home) => home.join(rest),
    None => PathBuf::from(path),
  }
}

#[cfg(test)]
mod tests {
  use super::{Destination, MergeOutcome, merge_field, split_destination, split_jump_target};

  #[test]
  fn splits_user_host_and_port_without_dropping_any_part() {
    assert_eq!(
      split_destination("dev@example.com:2222").unwrap(),
      Destination {
        user: Some("dev".into()),
        host: "example.com".into(),
        port: Some(2222),
      }
    );
    assert_eq!(
      split_destination("[::1]:22").unwrap(),
      Destination {
        user: None,
        host: "::1".into(),
        port: Some(22),
      }
    );
    assert_eq!(split_destination("example.com").unwrap().host, "example.com");
  }

  #[test]
  fn rejects_empty_or_zero_port() {
    assert!(split_destination("").is_err());
    assert!(split_destination("host:0").is_err());
    assert!(split_destination("host:99999").is_err());
  }

  #[test]
  fn jump_target_keeps_host_and_port_but_rejects_user() {
    assert_eq!(
      split_jump_target("bastion.example.com:2222").unwrap(),
      Destination {
        user: None,
        host: "bastion.example.com".into(),
        port: Some(2222),
      }
    );
    assert_eq!(
      split_jump_target("bastion.example.com").unwrap().port,
      None,
      "缺省端口由调用方按 22 处理"
    );
    assert!(split_jump_target("root@bastion.example.com").is_err());
  }

  #[test]
  fn merge_field_fills_empty_keeps_equal_and_reports_conflicts() {
    assert_eq!(merge_field("", "dev"), MergeOutcome::Fill);
    assert_eq!(merge_field(" dev ", "dev"), MergeOutcome::Unchanged);
    assert_eq!(merge_field("other", "dev"), MergeOutcome::Conflict);
  }
}
