//! SSH 连接弹窗：列表/编辑两视图、认证与跳板、离线转发草稿、保存计划，
//! 以及连接期的信任与密码询问。

use crate::state::{AppState, ConnectView, Modal};
use nsh_base::{table, table_body, table_cell, table_row};
use nsh_core::file_dialog::OpenDialog;
use nsh_core::prelude::*;
use std::rc::Rc;
use zhimaterm_connections::connect::{
  MergeOutcome, expand_home, merge_field, parse_target, split_destination, split_jump_target,
};
use zhimaterm_connections::connections::{SavedConnection, SavedCredentials, SavedForward, SavedJump};
use zhimaterm_connections::forward_rules::{ForwardKind, build_flow, saved_forward};
use zhimaterm_session::{ForwardRule, SshAuth, SshJump, SshTarget};
use zhimaterm_ui::scale::ui_text;
use zhimaterm_ui::widgets::{
  banner, color, empty_state_panel, kv_row, modal_card, modal_card_sized, note, primary_button, secondary_button,
  segment, text_input,
};

use super::{check_row, field_label, half, overlay, stacked};

fn text_action(label: &'static str, tint: fn() -> AdaptiveColor, on_press: impl Fn() + 'static) -> impl IntoElement {
  zhimaterm_ui::widgets::text_action(label, tint, on_press)
}

/// 一条转发规则草稿：与运行中「新增端口转发」共用 `forward_rules` 的校验。
/// 每条规则自持信号，编辑某一行不会重绘其他行；信号在连接模态的 owner
/// 下创建（连列表载入/新增也走 `owner.run`），模态关闭时一起释放。
#[derive(Clone, Copy, PartialEq)]
struct ForwardDraft {
  kind: Signal<ForwardKind>,
  all_interfaces: Signal<bool>,
  listen_port: Signal<String>,
  target_host: Signal<String>,
  target_port: Signal<String>,
}

impl ForwardDraft {
  fn new(
    kind: ForwardKind,
    all_interfaces: bool,
    listen_port: String,
    target_host: String,
    target_port: String,
  ) -> Self {
    Self {
      kind: signal(kind),
      all_interfaces: signal(all_interfaces),
      listen_port: signal(listen_port),
      target_host: signal(target_host),
      target_port: signal(target_port),
    }
  }

  fn from_saved(saved: &SavedForward) -> Self {
    match saved {
      SavedForward::Local {
        bind_addr,
        bind_port,
        target_host,
        target_port,
      } => Self::new(
        ForwardKind::Local,
        bind_addr.as_str() == "0.0.0.0",
        bind_port.to_string(),
        target_host.clone(),
        target_port.to_string(),
      ),
      SavedForward::Remote {
        remote_port,
        target_host,
        target_port,
      } => Self::new(
        ForwardKind::Remote,
        false,
        remote_port.to_string(),
        target_host.clone(),
        target_port.to_string(),
      ),
      SavedForward::Socks { bind_addr, bind_port } => Self::new(
        ForwardKind::Socks,
        bind_addr.as_str() == "0.0.0.0",
        bind_port.to_string(),
        String::new(),
        String::new(),
      ),
    }
  }

  fn flow(&self) -> Result<zhimaterm_session::ForwardFlow, String> {
    build_flow(
      self.kind.get(),
      self.all_interfaces.get(),
      &self.listen_port.get(),
      &self.target_host.get(),
      &self.target_port.get(),
    )
  }

  fn saved(&self) -> Result<SavedForward, String> {
    self.flow().map(|flow| saved_forward(&flow))
  }
}

#[derive(Clone, Copy)]
struct ConnectFields {
  name: Signal<String>,
  host: Signal<String>,
  port: Signal<String>,
  user: Signal<String>,
  password: Signal<String>,
  key_path: Signal<String>,
  key_passphrase: Signal<String>,
  use_agent: Signal<bool>,
  forward_agent: Signal<bool>,
  jump_enabled: Signal<bool>,
  jump_target: Signal<String>,
  jump_user: Signal<String>,
  jump_key_path: Signal<String>,
  jump_key_passphrase: Signal<String>,
  jump_password: Signal<String>,
  jump_use_agent: Signal<bool>,
  forwards: Signal<Vec<ForwardDraft>>,
  editing: Signal<Option<String>>,
  saved: Signal<Vec<SavedConnection>>,
  error: Signal<Option<String>>,
  paste_error: Signal<Option<String>>,
  store_error: Signal<Option<String>>,
  stored_password: Signal<bool>,
  revealed: Signal<bool>,
  submitted: Signal<bool>,
}

/// 大分区：题名 + 右侧说明 + 横线。与 GPUI 版连接表单同一结构。
fn connect_section(title: &'static str, hint: Option<&'static str>) -> AnyElement {
  view()
    .flex_col()
    .gap(px(6.0))
    .child(
      view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
          text(title)
            .text_size(ui_text(13.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
        )
        .children(hint.map(|hint| {
          text(hint)
            .text_size(ui_text(10.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
        })),
    )
    .child(
      view()
        .h(px(1.0))
        .w_full()
        .bg(move || color(zhimaterm_ui::theme::tokens().border_subtle)),
    )
    .into_element()
}

fn field_error(message: impl IntoReactive<SharedString>) -> AnyElement {
  text(message)
    .text_size(ui_text(10.0))
    .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text))
    .into_element()
}

fn stacked_error(
  label: &'static str,
  error: impl Fn() -> Option<String> + 'static,
  control: impl IntoElement,
) -> AnyElement {
  view()
    .flex_col()
    .gap(px(4.0))
    .child(
      view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .min_w(px(0.0))
        .child(field_label(label))
        .child(dynamic(move || match error() {
          Some(message) => field_error(message),
          None => view().into_element(),
        })),
    )
    .child(control)
    .into_element()
}

fn check_row_caption(label: &'static str, hint: impl IntoReactive<SharedString>, value: Signal<bool>) -> AnyElement {
  view()
    .flex_col()
    .gap(px(2.0))
    .child(check_row(label, value))
    .child(
      text(hint)
        .text_size(ui_text(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .into_element()
}

fn host_error(fields: ConnectFields) -> impl Fn() -> Option<String> + 'static {
  move || {
    if let Some(message) = fields.paste_error.get() {
      return Some(message);
    }
    (fields.submitted.get() && fields.host.get().trim().is_empty()).then(|| "请填写主机".to_owned())
  }
}

fn port_error(fields: ConnectFields) -> impl Fn() -> Option<String> + 'static {
  move || {
    if !fields.submitted.get() {
      return None;
    }
    let text = fields.port.get();
    let text = text.trim();
    if text.is_empty() {
      return None;
    }
    match text.parse::<u16>() {
      Ok(0) => Some("端口不能为 0".to_owned()),
      Ok(_) => None,
      Err(_) => Some(format!("端口不是 1-65535 的数字：{text}")),
    }
  }
}

fn user_error(fields: ConnectFields) -> impl Fn() -> Option<String> + 'static {
  move || (fields.submitted.get() && fields.user.get().trim().is_empty()).then(|| "请填写用户名".to_owned())
}

fn jump_target_error(fields: ConnectFields) -> impl Fn() -> Option<String> + 'static {
  move || {
    if !fields.submitted.get() || !fields.jump_enabled.get() {
      return None;
    }
    split_jump_target(fields.jump_target.get().trim()).err()
  }
}

fn jump_user_error(fields: ConnectFields) -> impl Fn() -> Option<String> + 'static {
  move || {
    (fields.submitted.get() && fields.jump_enabled.get() && fields.jump_user.get().trim().is_empty())
      .then(|| "请填写用户名".to_owned())
  }
}

fn jump_password_error(fields: ConnectFields) -> impl Fn() -> Option<String> + 'static {
  move || {
    if !fields.submitted.get() || !fields.jump_enabled.get() {
      return None;
    }
    if !fields.jump_use_agent.get()
      && fields.jump_key_path.get().trim().is_empty()
      && fields.jump_password.get().is_empty()
    {
      Some("跳板机没有认证信息：请启用 ssh-agent、填写私钥文件或密码".to_owned())
    } else {
      None
    }
  }
}

/// 主机字段里粘贴的 `[user@]host[:port]` 拆进「用户」「端口」；冲突时不写入，
/// 让用户自己二选一（与 GPUI 版 `expand_host` 同一口径）。
fn paste_host(fields: ConnectFields) -> Result<(), String> {
  let destination = split_destination(&fields.host.get())?;
  if destination.user.is_none() && destination.port.is_none() {
    return Ok(());
  }
  if let Some(user) = &destination.user {
    match merge_field(&fields.user.get(), user) {
      MergeOutcome::Fill | MergeOutcome::Unchanged => {}
      MergeOutcome::Conflict => {
        return Err(format!(
          "已经是 {}，主机里粘贴的是 {user}：请二选一",
          fields.user.get().trim()
        ));
      }
    }
  }
  if let Some(port) = destination.port {
    let port = port.to_string();
    match merge_field(&fields.port.get(), &port) {
      MergeOutcome::Fill | MergeOutcome::Unchanged => {}
      MergeOutcome::Conflict => {
        return Err(format!(
          "已经是 {}，主机里粘贴的是 {port}：请二选一",
          fields.port.get().trim()
        ));
      }
    }
  }
  if let Some(user) = destination.user {
    fields.user.set(user);
  }
  if let Some(port) = destination.port {
    fields.port.set(port.to_string());
  }
  fields.host.set(destination.host);
  fields.paste_error.set(None);
  Ok(())
}

fn validate_connect(fields: ConnectFields) -> bool {
  fields.submitted.set(true);
  if let Err(message) = paste_host(fields) {
    fields.paste_error.set(Some(message));
    return false;
  }
  if parse_target(&fields.host.get(), &fields.port.get(), &fields.user.get()).is_err() {
    return false;
  }
  if fields.jump_enabled.get() {
    let jump_target_ok = split_jump_target(fields.jump_target.get().trim()).is_ok();
    let jump_user_ok = !fields.jump_user.get().trim().is_empty();
    let jump_auth_ok = fields.jump_use_agent.get()
      || !fields.jump_key_path.get().trim().is_empty()
      || !fields.jump_password.get().is_empty();
    if !jump_target_ok || !jump_user_ok || !jump_auth_ok {
      return false;
    }
  }
  fields.forwards.get().iter().all(|draft| draft.flow().is_ok())
}

fn saved_connection_of(fields: ConnectFields) -> Result<SavedConnection, String> {
  let (host, port, user) =
    parse_target(&fields.host.get(), &fields.port.get(), &fields.user.get()).map_err(|(_, message)| message)?;
  let key_path = fields.key_path.get().trim().to_owned();
  let mut forwards = Vec::new();
  for draft in fields.forwards.get() {
    forwards.push(draft.saved()?);
  }
  let jump = if fields.jump_enabled.get() {
    let destination = split_jump_target(fields.jump_target.get().trim())?;
    let jump_user = fields.jump_user.get().trim().to_owned();
    if jump_user.is_empty() {
      return Err("请填写跳板用户名".to_owned());
    }
    let jump_key_path = fields.jump_key_path.get().trim().to_owned();
    Some(SavedJump {
      host: destination.host,
      port: destination.port.unwrap_or(22),
      user: jump_user,
      credentials: SavedCredentials {
        use_agent: fields.jump_use_agent.get(),
        key_path: (!jump_key_path.is_empty()).then_some(jump_key_path),
      },
    })
  } else {
    None
  };
  let name = fields.name.get().trim().to_owned();
  Ok(SavedConnection {
    id: fields
      .editing
      .get()
      .unwrap_or_else(zhimaterm_connections::connections::new_id),
    name: (!name.is_empty()).then_some(name),
    host,
    port,
    user,
    credentials: SavedCredentials {
      use_agent: fields.use_agent.get(),
      key_path: (!key_path.is_empty()).then_some(key_path),
    },
    forward_agent: fields.forward_agent.get(),
    forwards,
    // 外壳按「输入了密码或旧条目已记住」重算，这里只带当前认知
    remember_password: fields.stored_password.get(),
    jump,
  })
}

fn target_of_fields(fields: ConnectFields, credential_id: Option<String>) -> Result<SshTarget, String> {
  let (host, port, user) =
    parse_target(&fields.host.get(), &fields.port.get(), &fields.user.get()).map_err(|(_, message)| message)?;
  let key_path = fields.key_path.get().trim().to_owned();
  let key_passphrase = fields.key_passphrase.get();
  let password = fields.password.get();
  let auth = SshAuth {
    use_agent: fields.use_agent.get(),
    key_path: if key_path.is_empty() {
      std::path::PathBuf::new()
    } else {
      expand_home(&key_path)
    },
    key_passphrase: (!key_passphrase.is_empty()).then_some(key_passphrase),
    password: (!password.is_empty()).then_some(password),
  };
  let mut forwards = Vec::new();
  for (index, draft) in fields.forwards.get().into_iter().enumerate() {
    forwards.push(ForwardRule {
      id: index as zhimaterm_session::ForwardId,
      flow: draft.flow()?,
    });
  }
  let jump = if fields.jump_enabled.get() {
    let destination = split_jump_target(fields.jump_target.get().trim())?;
    let jump_user = fields.jump_user.get().trim().to_owned();
    if jump_user.is_empty() {
      return Err("请填写跳板用户名".to_owned());
    }
    let jump_key_path = fields.jump_key_path.get().trim().to_owned();
    let jump_key_passphrase = fields.jump_key_passphrase.get();
    let jump_password = fields.jump_password.get();
    Some(Box::new(SshJump {
      host: destination.host,
      port: destination.port.unwrap_or(22),
      user: jump_user,
      auth: SshAuth {
        use_agent: fields.jump_use_agent.get(),
        key_path: if jump_key_path.is_empty() {
          std::path::PathBuf::new()
        } else {
          expand_home(&jump_key_path)
        },
        key_passphrase: (!jump_key_passphrase.is_empty()).then_some(jump_key_passphrase),
        password: (!jump_password.is_empty()).then_some(jump_password),
      },
    }))
  } else {
    None
  };
  Ok(SshTarget {
    host,
    port,
    user,
    auth,
    forward_agent: fields.forward_agent.get(),
    forwards,
    jump,
    credential_id,
  })
}

fn toggle_reveal(fields: ConnectFields) {
  if fields.revealed.get() {
    fields.revealed.set(false);
    return;
  }
  if fields.password.get().is_empty()
    && fields.stored_password.get()
    && let Some(id) = fields.editing.get()
  {
    match zhimaterm_connections::keychain::load(&id) {
      Ok(Some(password)) => fields.password.set(password),
      Ok(None) => fields
        .error
        .set(Some("这条连接已记住密码，但系统钥匙串里读不到".to_owned())),
      Err(error) => fields.error.set(Some(format!("读取钥匙串失败：{error:#}"))),
    }
  }
  fields.revealed.set(true);
}

fn connect_password_input(fields: ConnectFields, state: Rc<AppState>) -> AnyElement {
  let placeholder = move || {
    if fields.password.get().is_empty() && fields.stored_password.get() && !fields.revealed.get() {
      "已保存，点「显示」查看".to_owned()
    } else {
      "密码".to_owned()
    }
  };
  view()
    .relative()
    .w_full()
    .child(submit_on_enter(
      text_input(placeholder)
        .test_id("connect-password")
        .w_full()
        .pr(px(44.0))
        .masked(move || !fields.revealed.get())
        .value(fields.password)
        .on_change(move |text: &str| {
          fields.password.set(text.to_owned());
          fields.error.set(None);
        }),
      fields,
      state,
    ))
    .child(
      view()
        .absolute()
        .right(px(4.0))
        .top_0()
        .bottom_0()
        .items_center()
        .justify_center()
        .child(
          view()
            .h(px(22.0))
            .px(px(5.0))
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .role(nsh_core::AccessibilityRole::Button)
            .label(move || {
              if fields.revealed.get() {
                "隐藏密码"
              } else {
                "显示密码"
              }
            })
            .hover(move |s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_row_hover)))
            .active(|s| s.opacity(0.75))
            .on_press(move || toggle_reveal(fields))
            .child(
              text(move || if fields.revealed.get() { "隐藏" } else { "显示" })
                .text_size(ui_text(10.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            ),
        ),
    )
    .into_element()
}

fn reset_connect_form(fields: ConnectFields) {
  fields.name.set(String::new());
  fields.host.set(String::new());
  fields.port.set(String::new());
  fields.user.set(String::new());
  fields.password.set(String::new());
  fields.key_path.set(String::new());
  fields.key_passphrase.set(String::new());
  fields.use_agent.set(true);
  fields.forward_agent.set(false);
  fields.jump_enabled.set(false);
  fields.jump_target.set(String::new());
  fields.jump_user.set(String::new());
  fields.jump_key_path.set(String::new());
  fields.jump_key_passphrase.set(String::new());
  fields.jump_password.set(String::new());
  fields.jump_use_agent.set(true);
  fields.forwards.set(Vec::new());
  fields.editing.set(None);
  fields.stored_password.set(false);
  fields.revealed.set(false);
  fields.error.set(None);
  fields.paste_error.set(None);
  fields.submitted.set(false);
}

fn load_connect_form(fields: ConnectFields, saved: &SavedConnection, owner: &Owner) {
  fields.name.set(saved.name.clone().unwrap_or_default());
  fields.host.set(saved.host.clone());
  fields.port.set(saved.port.to_string());
  fields.user.set(saved.user.clone());
  fields.password.set(String::new());
  fields.key_passphrase.set(String::new());
  fields
    .key_path
    .set(saved.credentials.key_path.clone().unwrap_or_default());
  fields.use_agent.set(saved.credentials.use_agent);
  fields.forward_agent.set(saved.forward_agent);
  fields.jump_enabled.set(saved.jump.is_some());
  match &saved.jump {
    Some(jump) => {
      fields.jump_target.set(if jump.port == 22 {
        jump.host.clone()
      } else {
        format!("{}:{}", jump.host, jump.port)
      });
      fields.jump_user.set(jump.user.clone());
      fields
        .jump_key_path
        .set(jump.credentials.key_path.clone().unwrap_or_default());
      fields.jump_use_agent.set(jump.credentials.use_agent);
    }
    None => {
      fields.jump_target.set(String::new());
      fields.jump_user.set(String::new());
      fields.jump_key_path.set(String::new());
      fields.jump_use_agent.set(true);
    }
  }
  fields.jump_key_passphrase.set(String::new());
  fields.jump_password.set(String::new());
  fields.forwards.set(
    saved
      .forwards
      .iter()
      .map(|forward| owner.run(|| ForwardDraft::from_saved(forward)))
      .collect(),
  );
  fields.editing.set(Some(saved.id.clone()));
  fields.stored_password.set(saved.remember_password);
  fields.revealed.set(false);
  fields.error.set(None);
  fields.paste_error.set(None);
  fields.submitted.set(false);
}

fn commit_connect(fields: ConnectFields, state: Rc<AppState>, connect_after: bool) {
  fields.error.set(None);
  if !validate_connect(fields) {
    return;
  }
  let connection = match saved_connection_of(fields) {
    Ok(connection) => connection,
    Err(message) => {
      fields.error.set(Some(message));
      return;
    }
  };
  let id = connection.id.clone();
  let name = connection.name.clone();
  let password = fields.password.get();
  let typed_password = !password.is_empty();
  let password = typed_password.then_some(password);
  match state.save_connection_entry(connection, password) {
    Ok(()) => {
      fields.editing.set(Some(id.clone()));
      if typed_password {
        fields.stored_password.set(true);
      }
      fields.submitted.set(false);
      fields.saved.set(state.saved_connections());
      if connect_after {
        let credential_id = fields.stored_password.get().then(|| id.clone());
        match target_of_fields(fields, credential_id.clone()) {
          Ok(target) => {
            state.connect_ssh_target(target, name, credential_id);
            state.modal.set(Modal::None);
          }
          Err(message) => {
            fields.submitted.set(true);
            fields.error.set(Some(message));
          }
        }
      } else {
        state.connect_view.set(ConnectView::List);
      }
    }
    Err(message) => fields.error.set(Some(message)),
  }
}

fn submit_on_enter(
  input: nsh_core::element::Input,
  fields: ConnectFields,
  state: Rc<AppState>,
) -> nsh_core::element::Input {
  input.on_submit(move |_: &str| {
    if state.connect_view.get() == ConnectView::Edit {
      commit_connect(fields, state.clone(), false);
    }
  })
}

fn connect_target_section(fields: ConnectFields, state: Rc<AppState>) -> AnyElement {
  view()
    .flex_col()
    .gap(px(8.0))
    .child(connect_section("目标", None))
    .child(stacked(
      "名称",
      submit_on_enter(
        text_input("可选，留空显示 用户@主机:端口")
          .test_id("connect-name")
          .value(fields.name)
          .on_change(move |text: &str| fields.name.set(text.to_owned())),
        fields,
        state.clone(),
      ),
    ))
    .child(stacked_error(
      "主机",
      host_error(fields),
      submit_on_enter(
        text_input("example.com（或粘贴 user@example.com）")
          .test_id("connect-host")
          .auto_focus(true)
          .value(fields.host)
          .on_change(move |text: &str| {
            fields.host.set(text.to_owned());
            fields.paste_error.set(None);
          })
          .on_blur(move || {
            if let Err(message) = paste_host(fields) {
              fields.paste_error.set(Some(message));
            }
          }),
        fields,
        state.clone(),
      ),
    ))
    .child(
      view()
        .flex_row()
        .gap(px(8.0))
        .child(half(stacked_error(
          "端口",
          port_error(fields),
          submit_on_enter(
            text_input("22")
              .test_id("connect-port")
              .value(fields.port)
              .on_change(move |text: &str| fields.port.set(text.to_owned())),
            fields,
            state.clone(),
          ),
        )))
        .child(half(stacked_error(
          "用户",
          user_error(fields),
          submit_on_enter(
            text_input("用户名")
              .test_id("connect-user")
              .value(fields.user)
              .on_change(move |text: &str| fields.user.set(text.to_owned())),
            fields,
            state.clone(),
          ),
        ))),
    )
    .into_element()
}

fn connect_auth_section(fields: ConnectFields, state: Rc<AppState>, owner: Rc<Owner>) -> AnyElement {
  let agent_hint = move || {
    if fields.use_agent.get() {
      "本机 agent 里的钥匙自动参与认证"
    } else {
      "已关闭：只用下面填写的认证信息"
    }
  };
  view()
    .flex_col()
    .gap(px(8.0))
    .child(connect_section(
      "认证信息",
      Some("都可选；按 agent → 私钥 → 密码 顺序尝试"),
    ))
    .child(
      view()
        .flex_row()
        .gap(px(8.0))
        .child(half(check_row_caption(
          "使用本地 ssh-agent",
          agent_hint,
          fields.use_agent,
        )))
        .child(half(check_row_caption(
          "转发 agent 到远端",
          "私钥不出本机",
          fields.forward_agent,
        ))),
    )
    .child(
      view()
        .flex_row()
        .items_end()
        .gap(px(6.0))
        .child(half(stacked(
          "私钥文件",
          submit_on_enter(
            text_input("~/.ssh/id_ed25519")
              .test_id("connect-key-path")
              .value(fields.key_path)
              .on_change(move |text: &str| fields.key_path.set(text.to_owned())),
            fields,
            state.clone(),
          ),
        )))
        .child(secondary_button("选择", move || {
          let pick_owner = owner.clone();
          let picked = pick_paths(OpenDialog::files().multiple(false));
          spawn(async move {
            if let Ok(Some(paths)) = picked.await
              && pick_owner.is_live()
              && let Some(path) = paths.into_iter().next()
            {
              fields.key_path.set(path.to_string_lossy().into_owned());
            }
          });
        })),
    )
    .child(
      view()
        .flex_row()
        .gap(px(8.0))
        .child(half(stacked(
          "私钥口令",
          submit_on_enter(
            text_input("私钥口令")
              .test_id("connect-key-passphrase")
              .masked(true)
              .value(fields.key_passphrase)
              .on_change(move |text: &str| fields.key_passphrase.set(text.to_owned())),
            fields,
            state.clone(),
          ),
        )))
        .child(half(stacked("密码", connect_password_input(fields, state.clone())))),
    )
    .child(note("输入并保存即写入系统钥匙串；留空沿用已存的"))
    .into_element()
}

fn connect_jump_section(fields: ConnectFields, state: Rc<AppState>) -> AnyElement {
  let jump_hint = move || {
    if fields.jump_enabled.get() {
      "第二跳登录需要配合认证信息里的「转发 agent 到远端」"
    } else {
      ""
    }
  };
  let jump_agent_hint = move || {
    if fields.jump_use_agent.get() {
      "本机 agent 里的钥匙自动参与跳板认证"
    } else {
      "已关闭：只用下面填写的认证信息"
    }
  };
  view()
    .flex_col()
    .gap(px(8.0))
    .child(connect_section(
      "跳板机",
      Some("连接经跳板转发（ProxyJump）；跳板密码只在内存，不进钥匙串"),
    ))
    .child(check_row_caption("经跳板机连接", jump_hint, fields.jump_enabled))
    .child(
      view()
        .flex_row()
        .gap(px(8.0))
        .child(half(stacked_error(
          "跳板主机[:端口]",
          jump_target_error(fields),
          submit_on_enter(
            text_input("bastion.example.com:22")
              .test_id("connect-jump-target")
              .value(fields.jump_target)
              .on_change(move |text: &str| fields.jump_target.set(text.to_owned())),
            fields,
            state.clone(),
          ),
        )))
        .child(half(stacked_error(
          "跳板用户",
          jump_user_error(fields),
          submit_on_enter(
            text_input("跳板用户名")
              .test_id("connect-jump-user")
              .value(fields.jump_user)
              .on_change(move |text: &str| fields.jump_user.set(text.to_owned())),
            fields,
            state.clone(),
          ),
        ))),
    )
    .child(check_row_caption(
      "跳板用本地 ssh-agent",
      jump_agent_hint,
      fields.jump_use_agent,
    ))
    .child(stacked(
      "跳板私钥文件",
      submit_on_enter(
        text_input("~/.ssh/id_ed25519")
          .test_id("connect-jump-key-path")
          .value(fields.jump_key_path)
          .on_change(move |text: &str| fields.jump_key_path.set(text.to_owned())),
        fields,
        state.clone(),
      ),
    ))
    .child(
      view()
        .flex_row()
        .gap(px(8.0))
        .child(half(stacked(
          "跳板私钥口令",
          submit_on_enter(
            text_input("跳板私钥口令")
              .test_id("connect-jump-key-passphrase")
              .masked(true)
              .value(fields.jump_key_passphrase)
              .on_change(move |text: &str| fields.jump_key_passphrase.set(text.to_owned())),
            fields,
            state.clone(),
          ),
        )))
        .child(half(stacked_error(
          "跳板密码",
          jump_password_error(fields),
          submit_on_enter(
            text_input("跳板密码")
              .test_id("connect-jump-password")
              .masked(true)
              .value(fields.jump_password)
              .on_change(move |text: &str| fields.jump_password.set(text.to_owned())),
            fields,
            state.clone(),
          ),
        ))),
    )
    .into_element()
}

fn connect_forward_row(index: usize, draft: ForwardDraft, fields: ConnectFields, state: Rc<AppState>) -> AnyElement {
  let remove = move || {
    fields.forwards.update(|list| {
      if index < list.len() {
        list.remove(index);
      }
    });
  };
  let listen_line = view()
    .flex_row()
    .items_center()
    .gap(px(6.0))
    .child(
      view().w(px(52.0)).flex_none().child(
        text("监听")
          .text_size(ui_text(10.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
      ),
    )
    .child(
      view()
        .flex_row()
        .gap(px(1.0))
        .p(px(2.0))
        .rounded(px(5.0))
        .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
        .children(ForwardKind::ALL.iter().copied().map(|kind| {
          segment(
            kind.label(),
            move || draft.kind.get() == kind,
            move || draft.kind.set(kind),
          )
        })),
    )
    .child(when(
      move || draft.kind.get().listens_locally(),
      move || check_row("对外网开放", draft.all_interfaces),
    ))
    .child(
      view().w(px(86.0)).child(submit_on_enter(
        text_input("端口")
          .test_id(format!("connect-forward-{index}-listen").as_str())
          .value(draft.listen_port)
          .on_change(move |text: &str| draft.listen_port.set(text.to_owned())),
        fields,
        state.clone(),
      )),
    )
    .child(view().flex_1())
    .child(
      view()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(4.0))
        .hover(move |s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_row_hover)))
        .on_press(remove)
        .child(
          text("✕")
            .text_size(ui_text(11.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
        ),
    );
  let target_line = when(
    move || draft.kind.get().needs_target(),
    move || {
      view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
          view().w(px(52.0)).flex_none().child(
            text("转发到")
              .text_size(ui_text(10.0))
              .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
          ),
        )
        .child(
          view().flex_1().min_w(px(80.0)).child(submit_on_enter(
            text_input("目标主机")
              .test_id(format!("connect-forward-{index}-target-host").as_str())
              .value(draft.target_host)
              .on_change(move |text: &str| draft.target_host.set(text.to_owned())),
            fields,
            state.clone(),
          )),
        )
        .child(
          view().w(px(86.0)).child(submit_on_enter(
            text_input("端口")
              .test_id(format!("connect-forward-{index}-target-port").as_str())
              .value(draft.target_port)
              .on_change(move |text: &str| draft.target_port.set(text.to_owned())),
            fields,
            state.clone(),
          )),
        )
        .into_element()
    },
  );
  view()
    .flex_col()
    .gap(px(6.0))
    .p(px(8.0))
    .rounded(px(6.0))
    .border_1()
    .border_color(move || color(zhimaterm_ui::theme::tokens().border_divider))
    .child(listen_line)
    .child(target_line)
    .child(dynamic(move || {
      if !fields.submitted.get() {
        return view().into_element();
      }
      match draft.flow() {
        Ok(_) => view().into_element(),
        Err(message) => field_error(message),
      }
    }))
    .into_element()
}

fn connect_forward_section(fields: ConnectFields, state: Rc<AppState>, owner: Rc<Owner>) -> AnyElement {
  view()
    .flex_col()
    .gap(px(8.0))
    .child(connect_section("端口转发", Some("建立连接时生效；单条失败不影响会话")))
    .child(dynamic(move || {
      let rows = fields.forwards.get();
      view()
        .flex_col()
        .gap(px(6.0))
        .children(
          rows
            .into_iter()
            .enumerate()
            .map(|(index, draft)| connect_forward_row(index, draft, fields, state.clone())),
        )
        .into_element()
    }))
    .child(view().flex_row().child(secondary_button("＋ 添加转发规则", move || {
      let draft =
        owner.run(|| ForwardDraft::new(ForwardKind::Local, false, String::new(), String::new(), String::new()));
      fields.forwards.update(|list| list.push(draft));
    })))
    .into_element()
}

fn connect_list_body(state: Rc<AppState>, fields: ConnectFields, owner: Rc<Owner>) -> AnyElement {
  let items = fields.saved.get();
  if let Some(message) = fields.store_error.get() {
    return view()
      .p(px(14.0))
      .child(banner(format!("保存的连接不可用：{message}"), true))
      .into_element();
  }
  let body = if items.is_empty() {
    view()
      .w_full()
      .py(px(56.0))
      .flex_col()
      .child(empty_state_panel("还没有保存的连接", "点底栏「新建连接」添加第一条"))
      .into_element()
  } else {
    table()
      .w_full()
      .flex_col()
      .child(
        table_body()
          .w_full()
          .flex_col()
          .gap(px(2.0))
          .children(items.into_iter().map(|connection| {
            let connect_state = state.clone();
            let connect_view_state = state.clone();
            let edit_state = state.clone();
            let delete_state = state.clone();
            let connection_for_connect = connection.clone();
            let connection_for_edit = connection.clone();
            let id_for_delete = connection.id.clone();
            let saved = fields.saved;
            let edit_fields = fields;
            let connect_owner = owner.clone();
            let edit_owner = owner.clone();
            table_row()
              .w_full()
              .child(
                table_cell().w_full().child(
                  view()
                    .test_id(format!("connect-row-{}", connection.id).as_str())
                    .h(px(46.0))
                    .px_2()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .rounded(px(5.0))
                    .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
                    .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_row_hover)))
                    .child(
                      view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_col()
                        .justify_center()
                        .child(
                          text(connection.display_name())
                            .number_of_lines(1)
                            .text_size(ui_text(11.0))
                            .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
                        )
                        .child(
                          text({
                            let mut parts = Vec::new();
                            if connection.name.is_some() {
                              parts.push(connection.target_label());
                            }
                            parts.push(connection.credentials.label());
                            if connection.credentials.password_only() && !connection.remember_password {
                              parts.push("需输入".to_owned());
                            }
                            if connection.forward_agent {
                              parts.push("转发 agent".to_owned());
                            }
                            if !connection.forwards.is_empty() {
                              parts.push(format!("{} 条转发", connection.forwards.len()));
                            }
                            parts.join(" · ")
                          })
                          .number_of_lines(1)
                          .text_size(ui_text(9.0))
                          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
                        ),
                    )
                    .child(text_action(
                      "连接",
                      || color(zhimaterm_ui::theme::tokens().accent),
                      move || match connect_state.connect_saved(&connection_for_connect) {
                        Ok(()) => connect_state.modal.set(Modal::None),
                        Err(message) => {
                          load_connect_form(edit_fields, &connection_for_connect, &connect_owner);
                          edit_fields.error.set(Some(message));
                          connect_view_state.connect_view.set(ConnectView::Edit);
                        }
                      },
                    ))
                    .child(text_action(
                      "编辑",
                      || color(zhimaterm_ui::theme::tokens().fg_secondary),
                      move || {
                        load_connect_form(edit_fields, &connection_for_edit, &edit_owner);
                        edit_state.connect_view.set(ConnectView::Edit);
                      },
                    ))
                    .child(text_action(
                      "删除",
                      || color(zhimaterm_ui::theme::tokens().danger_text),
                      move || match delete_state.remove_saved(&id_for_delete) {
                        Ok(()) => saved.set(delete_state.saved_connections()),
                        Err(message) => delete_state.set_toast(message),
                      },
                    )),
                ),
              )
              .into_element()
          }))
          .into_element(),
      )
      .into_element()
  };
  view()
    .w_full()
    .flex_1()
    .min_h(px(0.0))
    // 卡片内容区自带 px_4 内边距；列表用负边距铺到卡片右缘，把 16px
    // 内边距留给内容层——滚动条贴卡片边缘，不再悬在行动作文字旁。
    .child(
      scroll()
        .test_id("connect-list")
        .h_full()
        .mx(px(-16.0))
        .child(view().px(px(16.0)).child(body)),
    )
    .into_element()
}

fn connect_list_actions(state: Rc<AppState>, fields: ConnectFields) -> AnyElement {
  let new_state = state.clone();
  let close_state = state.clone();
  view()
    .w_full()
    .flex_row()
    .items_center()
    .gap(px(8.0))
    .child(secondary_button("新建连接", move || {
      reset_connect_form(fields);
      new_state.connect_view.set(ConnectView::Edit);
    }))
    .child(view().flex_1())
    .child(secondary_button("关闭 esc", move || {
      close_state.modal.set(Modal::None);
    }))
    .into_element()
}

fn connect_edit_actions(state: Rc<AppState>, fields: ConnectFields) -> AnyElement {
  let save_state = state.clone();
  let save_and_connect_state = state.clone();
  let back_state = state.clone();
  view()
    .w_full()
    .flex_row()
    .items_center()
    .gap(px(8.0))
    .child(primary_button("保存 ⏎", move || {
      commit_connect(fields, save_state.clone(), false);
    }))
    .child(secondary_button("保存并连接", move || {
      commit_connect(fields, save_and_connect_state.clone(), true);
    }))
    .child(
      view()
        .flex_1()
        .min_w(px(0.0))
        .child(dynamic(move || match fields.error.get() {
          Some(message) => field_error(message),
          None => view().into_element(),
        })),
    )
    .child(secondary_button("返回 esc", move || {
      back_state.connect_view.set(ConnectView::List);
    }))
    .into_element()
}

fn connect_edit_body(fields: ConnectFields, state: Rc<AppState>, owner: Rc<Owner>) -> AnyElement {
  let form = view()
    .w_full()
    .flex_col()
    .gap(px(16.0))
    .child(connect_target_section(fields, state.clone()))
    .child(connect_auth_section(fields, state.clone(), owner.clone()))
    .child(connect_jump_section(fields, state.clone()))
    .child(connect_forward_section(fields, state, owner));
  view()
    .w_full()
    .flex_1()
    .min_h(px(0.0))
    // 同列表：表单滚动区铺到卡片边缘，内边距在表单内容层。
    .child(scroll().h_full().mx(px(-16.0)).child(view().px(px(16.0)).child(form)))
    .into_element()
}

#[component]
pub(super) fn ConnectModal() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let fields = ConnectFields {
    name: signal(String::new()),
    host: signal(String::new()),
    port: signal(String::new()),
    user: signal(String::new()),
    password: signal(String::new()),
    key_path: signal(String::new()),
    key_passphrase: signal(String::new()),
    use_agent: signal(true),
    forward_agent: signal(false),
    jump_enabled: signal(false),
    jump_target: signal(String::new()),
    jump_user: signal(String::new()),
    jump_key_path: signal(String::new()),
    jump_key_passphrase: signal(String::new()),
    jump_password: signal(String::new()),
    jump_use_agent: signal(true),
    forwards: signal(Vec::new()),
    editing: signal(None::<String>),
    saved: signal(state.saved_connections()),
    error: signal(None::<String>),
    paste_error: signal(None::<String>),
    store_error: signal(state.saved_error()),
    stored_password: signal(false),
    revealed: signal(false),
    submitted: signal(false),
  };
  // 转发规则草稿在载入/新增时才创建，必须挂在模态自己的 owner 下；
  // 事件闭包里的 owner 会在事件结束时销毁，不能用来建信号。
  let field_owner = Rc::new(Owner::current());

  let height = {
    let state = state.clone();
    move || -> Length {
      if state.connect_view.get() == ConnectView::Edit {
        px(560.0).into()
      } else {
        let rows = fields.saved.get().len() as f32;
        px((rows * 48.0 + 118.0).clamp(240.0, 560.0)).into()
      }
    }
  };
  let content = {
    let state = state.clone();
    let owner = field_owner.clone();
    move || match state.connect_view.get() {
      ConnectView::List => connect_list_body(state.clone(), fields, owner.clone()),
      ConnectView::Edit => connect_edit_body(fields, state.clone(), owner.clone()),
    }
  };
  let actions = {
    let state = state.clone();
    move || match state.connect_view.get() {
      ConnectView::List => connect_list_actions(state.clone(), fields),
      ConnectView::Edit => connect_edit_actions(state.clone(), fields),
    }
  };

  // Enter 是编辑视图的保存（ADR-048）。输入框自己也把 Enter 当提交，
  // over_focused 让模态的绑定先于焦点控件拿到这个键；pass_through 让
  // 输入框在模态已切回列表后照常走自己的提交（guard 会跳过重复保存）。
  let enter_state = state.clone();
  let enter_owner = field_owner.clone();
  on_key_with(
    "enter",
    nsh_core::element::KeyOptions {
      when: nsh_core::keymap::When::Always,
      over_focused: nsh_core::keymap::OverFocused::Always,
      pass_through: true,
      ..Default::default()
    },
    move |_| {
      if enter_owner.is_live()
        && enter_state.modal.get() == Modal::Connect
        && enter_state.connect_view.get() == ConnectView::Edit
      {
        commit_connect(fields, enter_state.clone(), false);
      }
    },
  );

  let close_state = state.clone();
  let title_state = state.clone();
  overlay(
    move || close_state.modal.set(Modal::None),
    modal_card_sized(
      Percentage(55.0).into(),
      move || match title_state.connect_view.get() {
        ConnectView::List => "SSH 会话",
        ConnectView::Edit => "连接设置",
      },
      dynamic(content),
      dynamic(actions),
    )
    .test_id("connect-card")
    .min_w(px(520.0))
    .max_w(px(720.0))
    .h(height),
  )
}

pub(super) fn trust_modal(state: Rc<AppState>, id: usize) -> AnyElement {
  let Some(entry) = state.entry_by_id(id) else {
    return view().into_element();
  };
  let Some(request) = entry.trust.get() else {
    return view().into_element();
  };
  let changed = request.changed;
  let content = view()
    .flex_col()
    .gap_2()
    .child(
      text(if changed {
        "主机密钥已经变化，继续连接可能遭到中间人攻击。"
      } else {
        "首次连接这台主机，请核对 SHA-256 指纹后决定是否信任。"
      })
      .text_size(ui_text(11.0))
      .text_color(move || color(zhimaterm_ui::theme::tokens().warn)),
    )
    .child(field_info("主机", format!("{}:{}", request.host, request.port)))
    .child(field_info("算法", request.algorithm.clone()))
    .child(field_info("SHA-256", request.fingerprint.clone()));
  let accept_entry = entry.clone();
  let reject_entry = entry.clone();
  let backdrop_entry = entry.clone();
  let cancel_state = state.clone();
  let accept_state = state.clone();
  let backdrop_state = state.clone();
  overlay(
    move || {
      backdrop_entry.answer_trust(false);
      backdrop_state.modal.set(Modal::None);
    },
    modal_card(
      "主机密钥确认",
      content,
      view()
        .gap_2()
        .flex_row()
        .child(secondary_button("取消", move || {
          reject_entry.answer_trust(false);
          cancel_state.modal.set(Modal::None);
        }))
        .child(primary_button("信任并继续", move || {
          accept_entry.answer_trust(true);
          accept_state.modal.set(Modal::None);
        })),
    ),
  )
}

pub(super) fn password_modal(state: Rc<AppState>, id: usize) -> AnyElement {
  let Some(entry) = state.entry_by_id(id) else {
    return view().into_element();
  };
  let Some(account) = entry.password.get() else {
    return view().into_element();
  };
  let value = signal(String::new());
  let cancel_state = state.clone();
  let password_entry = entry.clone();
  let password_state = state.clone();
  let submit_entry = entry.clone();
  let submit_state = state.clone();
  let cancel_entry = entry.clone();
  let backdrop_entry = entry.clone();
  let backdrop_state = state.clone();
  overlay(
    move || {
      backdrop_entry.answer_password(None);
      backdrop_state.modal.set(Modal::None);
    },
    modal_card(
      "需要密码",
      view()
        .flex_col()
        .gap_2()
        .child(
          text(format!("{}@{}:{} 需要密码", account.user, account.host, account.port))
            .text_size(ui_text(11.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
        )
        .child(
          text_input("密码")
            .auto_focus(true)
            .masked(true)
            .value(value)
            .on_change(move |text: &str| value.set(text.to_owned()))
            .on_submit(move |_: &str| {
              let password = value.get();
              submit_entry.answer_password((!password.is_empty()).then_some(password));
              submit_state.modal.set(Modal::None);
            }),
        ),
      view()
        .gap_2()
        .flex_row()
        .child(secondary_button("取消", move || {
          cancel_entry.answer_password(None);
          cancel_state.modal.set(Modal::None);
        }))
        .child(primary_button("连接", move || {
          let password = value.get();
          password_entry.answer_password((!password.is_empty()).then_some(password));
          password_state.modal.set(Modal::None);
        })),
    ),
  )
}

fn field_info(label: &'static str, value: String) -> AnyElement {
  kv_row(label, value).into_element()
}
