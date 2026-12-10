//! 运行中端口转发的纯逻辑：类型标签、端口校验、规则投影与保存回写。
//!
//! 视图只做输入与状态展示；规则合法性、监听地址与 `SavedForward` 的映射
//! 都收在这里，供设置表单与运行浮层共用（ADR-011/038/072）。

use crate::connections::SavedForward;
use zhimaterm_session::{ForwardFlow, ForwardRule};

/// 转发类型：本地、远程、动态 SOCKS5。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForwardKind {
  Local,
  Remote,
  Socks,
}

impl ForwardKind {
  pub const ALL: [ForwardKind; 3] = [ForwardKind::Local, ForwardKind::Remote, ForwardKind::Socks];

  pub fn label(self) -> &'static str {
    match self {
      Self::Local => "本地转发",
      Self::Remote => "远程转发",
      Self::Socks => "SOCKS5",
    }
  }

  /// 本地监听类规则的监听地址字段名；远程转发没有本地监听。
  pub fn listens_locally(self) -> bool {
    !matches!(self, Self::Remote)
  }

  pub fn needs_target(self) -> bool {
    !matches!(self, Self::Socks)
  }
}

/// 端口：1–65535 的整数；0 只允许出现在监听端口的“系统分配”语义里，
/// 这里统一拒绝，避免表单保存后无法再次表达。
pub fn parse_port(text: &str, field: &str) -> Result<u16, String> {
  let port: u16 = text.trim().parse().map_err(|_| format!("{field}需为 1–65535 的整数"))?;
  if port == 0 {
    return Err(format!("{field}需为 1–65535 的整数"));
  }
  Ok(port)
}

/// 从表单字段构造一条新规则；`id` 由调用方按当前规则表分配。
#[allow(clippy::too_many_arguments)]
pub fn build_flow(
  kind: ForwardKind,
  all_interfaces: bool,
  listen_port: &str,
  target_host: &str,
  target_port: &str,
) -> Result<ForwardFlow, String> {
  match kind {
    ForwardKind::Local => Ok(ForwardFlow::Local {
      bind_addr: bind_addr(all_interfaces),
      bind_port: parse_port(listen_port, "监听端口")?,
      target_host: validate_target_host(target_host)?,
      target_port: parse_port(target_port, "目标端口")?,
    }),
    ForwardKind::Remote => Ok(ForwardFlow::Remote {
      remote_port: parse_port(listen_port, "远端监听端口")?,
      target_host: validate_target_host(target_host)?,
      target_port: parse_port(target_port, "目标端口")?,
    }),
    ForwardKind::Socks => Ok(ForwardFlow::Socks {
      bind_addr: bind_addr(all_interfaces),
      bind_port: parse_port(listen_port, "监听端口")?,
    }),
  }
}

pub fn build_rule(
  id: u64,
  kind: ForwardKind,
  all_interfaces: bool,
  listen_port: &str,
  target_host: &str,
  target_port: &str,
) -> Result<ForwardRule, String> {
  Ok(ForwardRule {
    id,
    flow: build_flow(kind, all_interfaces, listen_port, target_host, target_port)?,
  })
}

fn bind_addr(all_interfaces: bool) -> String {
  if all_interfaces {
    "0.0.0.0".to_owned()
  } else {
    "127.0.0.1".to_owned()
  }
}

fn validate_target_host(host: &str) -> Result<String, String> {
  let host = host.trim();
  if host.is_empty() {
    Err("目标主机不能为空".to_owned())
  } else {
    Ok(host.to_owned())
  }
}

/// 运行中规则回写保存连接：`ForwardFlow` → `SavedForward`（字段一一对应）。
pub fn saved_forward(flow: &ForwardFlow) -> SavedForward {
  match flow {
    ForwardFlow::Local {
      bind_addr,
      bind_port,
      target_host,
      target_port,
    } => SavedForward::Local {
      bind_addr: bind_addr.clone(),
      bind_port: *bind_port,
      target_host: target_host.clone(),
      target_port: *target_port,
    },
    ForwardFlow::Remote {
      remote_port,
      target_host,
      target_port,
    } => SavedForward::Remote {
      remote_port: *remote_port,
      target_host: target_host.clone(),
      target_port: *target_port,
    },
    ForwardFlow::Socks { bind_addr, bind_port } => SavedForward::Socks {
      bind_addr: bind_addr.clone(),
      bind_port: *bind_port,
    },
  }
}

#[cfg(test)]
mod tests {
  use super::{ForwardKind, build_flow, parse_port, saved_forward};
  use crate::connections::SavedForward;
  use zhimaterm_session::ForwardFlow;

  #[test]
  fn ports_reject_zero_non_numbers_and_out_of_range() {
    assert_eq!(parse_port(" 8080 ", "端口"), Ok(8080));
    assert!(parse_port("0", "端口").is_err());
    assert!(parse_port("65536", "端口").is_err());
    assert!(parse_port("x", "端口").is_err());
  }

  #[test]
  fn local_and_socks_rules_choose_the_bind_address() {
    assert_eq!(
      build_flow(ForwardKind::Local, false, "8080", "db", "5432").unwrap(),
      ForwardFlow::Local {
        bind_addr: "127.0.0.1".into(),
        bind_port: 8080,
        target_host: "db".into(),
        target_port: 5432,
      }
    );
    assert_eq!(
      build_flow(ForwardKind::Socks, true, "1080", "", "").unwrap(),
      ForwardFlow::Socks {
        bind_addr: "0.0.0.0".into(),
        bind_port: 1080,
      }
    );
    assert!(build_flow(ForwardKind::Local, false, "8080", " ", "5432").is_err());
  }

  #[test]
  fn saved_forward_matches_the_flow() {
    let flow = ForwardFlow::Remote {
      remote_port: 9000,
      target_host: "localhost".into(),
      target_port: 3000,
    };
    assert_eq!(
      saved_forward(&flow),
      SavedForward::Remote {
        remote_port: 9000,
        target_host: "localhost".into(),
        target_port: 3000,
      }
    );
  }
}
