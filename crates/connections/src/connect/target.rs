//! 已保存的连接 → 会话目标（列表直连路径，ADR-048，不经表单）。

use crate::connections::{SavedConnection, SavedForward};
use zhimaterm_session::{ForwardRule, SshAuth, SshJump, SshTarget};

use super::parse::expand_home;
use super::{Field, FormError};

/// 已保存的连接 → 会话目标（列表上直接连的路径，ADR-048，不经表单）。
///
/// 口令只有调用方交进来的 `password`（钥匙串回填或刚输入的）；私钥口令与
/// 跳板口令没有落盘来源，跳板只靠 agent/私钥。素材不够时报错（落在对应的口令
/// 字段上），由调用方决定要口令还是退到编辑视图。
pub fn target_of_saved(saved: &SavedConnection, password: Option<String>) -> Result<SshTarget, FormError> {
  let target = target_of_saved_allow_prompt(saved, password);
  if target.auth.is_empty() {
    return Err(FormError::at(Field::Auth, "这条连接需要密码"));
  }
  if target.jump.as_ref().is_some_and(|jump| jump.auth.is_empty()) {
    return Err(FormError::at(
      Field::JumpPassword,
      "跳板机只有密码认证：填好跳板密码后用「保存并连接」",
    ));
  }
  Ok(target)
}

/// 同 [`target_of_saved`]，但允许主认证或跳板认证为空：空着的那一段由
/// worker 在连接期向 UI 要临时密码（ADR-018 修订）。列表直连走这一条，
/// 避免为了问一次密码而丢掉保存的转发规则与跳板。
pub fn target_of_saved_allow_prompt(saved: &SavedConnection, password: Option<String>) -> SshTarget {
  let auth = SshAuth {
    use_agent: saved.credentials.use_agent,
    key_path: saved
      .credentials
      .key_path
      .as_deref()
      .map(expand_home)
      .unwrap_or_default(),
    key_passphrase: None,
    password: password.filter(|password| !password.is_empty()),
  };
  let forwards = saved
    .forwards
    .iter()
    .enumerate()
    .map(|(index, saved)| ForwardRule {
      id: index as zhimaterm_session::ForwardId,
      flow: flow_of_saved(saved),
    })
    .collect();
  let jump = saved.jump.as_ref().map(|jump| {
    let auth = SshAuth {
      use_agent: jump.credentials.use_agent,
      key_path: jump
        .credentials
        .key_path
        .as_deref()
        .map(expand_home)
        .unwrap_or_default(),
      key_passphrase: None,
      password: None,
    };
    Box::new(SshJump {
      host: jump.host.clone(),
      port: jump.port,
      user: jump.user.clone(),
      auth,
    })
  });
  SshTarget {
    host: saved.host.clone(),
    port: saved.port,
    user: saved.user.clone(),
    auth,
    forward_agent: saved.forward_agent,
    forwards,
    jump,
    // 记住了密码的条目带上凭据键：连接期密码路可按它自动取已存凭据
    credential_id: saved.remember_password.then(|| saved.id.clone()),
  }
}

/// 保存的转发规则 → 会话用的流（字段一一对应）。
fn flow_of_saved(saved: &SavedForward) -> zhimaterm_session::ForwardFlow {
  match saved {
    SavedForward::Local {
      bind_addr,
      bind_port,
      target_host,
      target_port,
    } => zhimaterm_session::ForwardFlow::Local {
      bind_addr: bind_addr.clone(),
      bind_port: *bind_port,
      target_host: target_host.clone(),
      target_port: *target_port,
    },
    SavedForward::Remote {
      remote_port,
      target_host,
      target_port,
    } => zhimaterm_session::ForwardFlow::Remote {
      remote_port: *remote_port,
      target_host: target_host.clone(),
      target_port: *target_port,
    },
    SavedForward::Socks { bind_addr, bind_port } => zhimaterm_session::ForwardFlow::Socks {
      bind_addr: bind_addr.clone(),
      bind_port: *bind_port,
    },
  }
}

#[cfg(test)]
mod tests {
  use super::{target_of_saved, target_of_saved_allow_prompt};
  use crate::connect::Field;
  use crate::connections::{SavedConnection, SavedCredentials, SavedForward, SavedJump};

  fn password_only() -> SavedConnection {
    SavedConnection {
      id: "conn-1".into(),
      name: Some("db".into()),
      host: "db.internal".into(),
      port: 22,
      user: "tester".into(),
      credentials: SavedCredentials {
        use_agent: false,
        key_path: None,
      },
      forward_agent: true,
      forwards: vec![SavedForward::Local {
        bind_addr: "127.0.0.1".into(),
        bind_port: 5432,
        target_host: "db".into(),
        target_port: 5432,
      }],
      remember_password: false,
      jump: Some(SavedJump {
        host: "bastion.internal".into(),
        port: 2222,
        user: "tester".into(),
        credentials: SavedCredentials {
          use_agent: false,
          key_path: None,
        },
      }),
    }
  }

  #[test]
  fn strict_target_reports_missing_main_and_jump_auth() {
    let saved = password_only();
    assert_eq!(target_of_saved(&saved, None).unwrap_err().field, Some(Field::Auth));
    assert_eq!(
      target_of_saved(&saved, Some("secret".into())).unwrap_err().field,
      Some(Field::JumpPassword)
    );
  }

  #[test]
  fn prompt_target_keeps_forwards_jump_and_forward_agent() {
    let saved = password_only();
    let target = target_of_saved_allow_prompt(&saved, None);
    assert!(target.auth.is_empty());
    assert!(target.forward_agent);
    assert_eq!(target.forwards.len(), 1);
    let jump = target.jump.as_ref().expect("跳板仍然保留");
    assert_eq!(jump.host, "bastion.internal");
    assert!(jump.auth.is_empty());
    assert!(target.credential_id.is_none());
  }
}
