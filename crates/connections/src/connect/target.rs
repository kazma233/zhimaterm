//! 已保存的连接 → 会话目标（列表直连路径，ADR-048，不经表单）。

use crate::connections::SavedConnection;
use zhimaterm_session::{ForwardRule, SshAuth, SshTarget};

use super::parse::expand_home;
use super::{Field, FormError};

/// 已保存的连接 → 会话目标（列表上直接连的路径，ADR-048，不经表单）。
///
/// 口令只有调用方交进来的 `password`（钥匙串回填或刚输入的）。认证素材为空
/// 时在连接前报错（ADR-076：不再在连接期向 UI 询问临时密码）。
pub fn target_of_saved(saved: &SavedConnection, password: Option<String>) -> Result<SshTarget, FormError> {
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
  if auth.is_empty() {
    return Err(FormError::at(Field::Auth, "请启用 ssh-agent、填写私钥文件或密码"));
  }
  let forwards = saved
    .forwards
    .iter()
    .enumerate()
    .map(|(index, saved)| match saved {
      crate::connections::SavedForward::Local {
        bind_addr,
        bind_port,
        target_host,
        target_port,
      } => ForwardRule {
        id: index as zhimaterm_session::ForwardId,
        bind_addr: bind_addr.clone(),
        bind_port: *bind_port,
        target_host: target_host.clone(),
        target_port: *target_port,
      },
    })
    .collect();
  Ok(SshTarget {
    host: saved.host.clone(),
    port: saved.port,
    user: saved.user.clone(),
    auth,
    forwards,
    behavior: saved.behavior.to_ssh(),
  })
}
