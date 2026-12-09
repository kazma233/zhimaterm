//! 模态层：设置、SSH 连接、快捷键、信任/密码询问、操作记录与关闭确认。
//!
//! 模态只读取外壳状态，写动作一律回 [`AppState`]；表单草稿由模态自持
//! （ADR-072）。遮罩与卡片是两个并列层，点卡片不会穿透到遮罩。

use std::rc::Rc;

use nsh_core::prelude::*;
use zhimaterm_base::input::{Scope, shortcut_reference};
use zhimaterm_connections::connections::SavedConnection;
use zhimaterm_recording::history::state_marker;
use zhimaterm_session::agent_hook::AgentHookTool;
use zhimaterm_session::agent_hook_install::{self, HookInstallState, HookIntegrationStatus};
use zhimaterm_terminal::backend::BackendKind;
use zhimaterm_ui::widgets::{
  banner, color, icon_button, modal_card, note, primary_button, secondary_button, section_label, segment, text_input,
};

use crate::settings::{self, SettingsValues};
use crate::state::{AppState, Modal};

#[component]
pub fn ModalLayer() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  dynamic(move || match state.modal.get() {
    Modal::None => view().into_element(),
    Modal::Settings => settings_modal().into_element(),
    Modal::Connect => connect_modal().into_element(),
    Modal::Theme => theme_modal(state.clone()),
    Modal::Shortcuts => shortcuts_modal().into_element(),
    Modal::History(id) => history_modal(state.clone(), id),
    Modal::Trust(id) => trust_modal(state.clone(), id),
    Modal::Password(id) => password_modal(state.clone(), id),
    Modal::ConfirmClose { tab, pane } => confirm_close(state.clone(), tab, pane),
  })
}

fn overlay(close: impl Fn() + 'static, card: impl IntoElement) -> AnyElement {
  view()
    .absolute()
    .top_0()
    .bottom_0()
    .left_0()
    .right_0()
    .items_center()
    .justify_center()
    .child(
      view()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_0()
        .bg(move || zhimaterm_ui::widgets::alpha(zhimaterm_ui::theme::tokens().overlay))
        .on_press(close),
    )
    .child(card)
    .into_element()
}

fn section(label: &'static str) -> impl IntoElement {
  section_label(label)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsSection {
  Fonts,
  Terminal,
  NewSession,
  Sessions,
  Hooks,
}

impl SettingsSection {
  const ALL: [SettingsSection; 5] = [
    SettingsSection::Fonts,
    SettingsSection::Terminal,
    SettingsSection::NewSession,
    SettingsSection::Sessions,
    SettingsSection::Hooks,
  ];

  fn label(self) -> &'static str {
    match self {
      SettingsSection::Fonts => "字体",
      SettingsSection::Terminal => "终端",
      SettingsSection::NewSession => "新会话",
      SettingsSection::Sessions => "会话记录",
      SettingsSection::Hooks => "Agent hooks",
    }
  }
}

fn stacked(label: &'static str, control: impl IntoElement) -> AnyElement {
  view()
    .flex_col()
    .gap(px(4.0))
    .child(
      text(label)
        .text_size(px(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .child(control)
    .into_element()
}

fn half(control: impl IntoElement) -> AnyElement {
  view().flex_1().min_w(px(0.0)).child(control).into_element()
}

fn check_row(label: &'static str, value: Signal<bool>) -> AnyElement {
  view()
    .flex_row()
    .items_center()
    .gap_2()
    .py(px(4.0))
    .role(nsh_core::AccessibilityRole::Checkbox)
    .accessibility_state(move || nsh_core::AccessibilityState {
      checked: Some(if value.get() {
        nsh_core::Checked::True
      } else {
        nsh_core::Checked::False
      }),
      ..nsh_core::AccessibilityState::default()
    })
    .on_press(move || value.update(|on| *on = !*on))
    .child(
      view()
        .size(px(14.0))
        .items_center()
        .justify_center()
        .rounded(px(3.0))
        .border_1()
        .border_color(move || {
          if value.get() {
            color(zhimaterm_ui::theme::tokens().bg_accent)
          } else {
            color(zhimaterm_ui::theme::tokens().border_control)
          }
        })
        .bg(move || {
          if value.get() {
            color(zhimaterm_ui::theme::tokens().bg_accent)
          } else {
            color(zhimaterm_ui::theme::tokens().bg_input)
          }
        })
        .children(value.get().then(|| {
          text("✓")
            .text_size(px(9.0))
            .text_color(move || {
              color(zhimaterm_base::theme::readable_on(
                zhimaterm_ui::theme::tokens().bg_accent,
              ))
            })
            .into_element()
        })),
    )
    .child(
      text(label)
        .text_size(px(11.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
    )
    .into_element()
}

#[component]
fn SettingsModal() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let snapshot = state.settings_snapshot();
  let (ligatures, features) = snapshot.form_ligature_features();
  let section = signal(SettingsSection::Fonts);
  let font_size = signal(snapshot.font_size_or_default().to_string());
  let font_family = signal(snapshot.font_family.clone().unwrap_or_else(|| "Menlo".to_owned()));
  let ui_font_family = signal(snapshot.ui_font_family.clone().unwrap_or_default());
  let ui_font_size = signal(snapshot.ui_font_size_or_default().to_string());
  let scrolling_history = signal(snapshot.scrolling_history_or_default().to_string());
  let local_shell = signal(snapshot.local_shell.clone().unwrap_or_default());
  let local_workdir = signal(snapshot.local_workdir.clone().unwrap_or_default());
  let text_editor = signal(snapshot.text_editor.clone().unwrap_or_default());
  let option_as_alt = signal(snapshot.option_as_alt);
  let terminal_backend = signal(snapshot.terminal_backend_or_default());
  let hook_statuses = signal(agent_hook_install::status_all());
  let hook_detected = signal(agent_hook_install::detected_tools());
  let hook_message = signal(None::<String>);
  let restore_scrollback = signal(snapshot.restore_scrollback_or_default());
  let restore_agent = signal(snapshot.restore_agent_sessions_or_default());
  let ligature_on = signal(ligatures);
  let features_text = signal(features);
  let error = signal(state.settings_error.get());
  let close_state = state.clone();
  let apply_state = state.clone();
  let open_state = state.clone();
  let existing = snapshot.clone();

  let mut nav = view()
    .test_id("settings-nav")
    .w(px(136.0))
    .h_full()
    .flex_none()
    .p_2()
    .gap(px(2.0))
    .flex_col()
    .border_r_1()
    .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle));
  for item in SettingsSection::ALL {
    nav = nav.child(
      view()
        .h(px(28.0))
        .flex_none()
        .flex_row()
        .items_center()
        .px_2()
        .rounded(px(5.0))
        .role(nsh_core::AccessibilityRole::Button)
        .label(item.label())
        .accessibility_state(move || nsh_core::AccessibilityState {
          selected: selected_section(section, item),
          ..nsh_core::AccessibilityState::default()
        })
        .bg(move || {
          if selected_section(section, item) {
            color(zhimaterm_ui::theme::tokens().bg_accent)
          } else {
            AdaptiveColor::TRANSPARENT
          }
        })
        .hover(move |s| {
          s.bg(move || {
            if selected_section(section, item) {
              color(zhimaterm_ui::theme::tokens().bg_accent)
            } else {
              color(zhimaterm_ui::theme::tokens().bg_hover)
            }
          })
        })
        .on_press(move || section.set(item))
        .child(text(item.label()).text_size(px(12.0)).text_color(move || {
          if selected_section(section, item) {
            color(zhimaterm_base::theme::readable_on(
              zhimaterm_ui::theme::tokens().bg_accent,
            ))
          } else {
            color(zhimaterm_ui::theme::tokens().fg_secondary)
          }
        })),
    );
  }

  let page = dynamic(move || match section.get() {
    SettingsSection::Fonts => view()
      .flex_col()
      .gap_3()
      .child(page_title("字体"))
      .child(
        view()
          .flex_row()
          .gap_3()
          .child(half(stacked(
            "界面字体",
            text_input("system-ui")
              .h(px(30.0))
              .value(ui_font_family)
              .on_change(move |text: &str| ui_font_family.set(text.to_owned())),
          )))
          .child(half(stacked(
            "界面字号",
            text_input("13")
              .h(px(30.0))
              .value(ui_font_size)
              .on_change(move |text: &str| ui_font_size.set(text.to_owned())),
          ))),
      )
      .child(note("nsh 0.8 暂未提供界面缩放；界面字号保存后待框架能力补齐。"))
      .child(
        view()
          .flex_row()
          .gap_3()
          .child(half(stacked(
            "终端字体",
            text_input("Menlo")
              .h(px(30.0))
              .value(font_family)
              .on_change(move |text: &str| font_family.set(text.to_owned())),
          )))
          .child(half(stacked(
            "终端字号",
            text_input("13")
              .h(px(30.0))
              .value(font_size)
              .on_change(move |text: &str| font_size.set(text.to_owned())),
          ))),
      )
      .child(check_row("连字（ligature）", ligature_on))
      .child(stacked(
        "字体特性",
        text_input("ss01 1, zero 1")
          .h(px(30.0))
          .value(features_text)
          .on_change(move |text: &str| features_text.set(text.to_owned())),
      ))
      .child(note(
        "连字与 OpenType 特性串已保存；nsh 0.8 的文本样式暂未暴露特性入口。",
      ))
      .into_element(),
    SettingsSection::Terminal => view()
      .flex_col()
      .gap_3()
      .child(page_title("终端"))
      .child(stacked(
        "终端核心（仅影响新会话）",
        view()
          .flex_row()
          .gap_1()
          .p(px(2.0))
          .rounded(px(5.0))
          .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
          .children(BackendKind::available().iter().copied().map(|backend| {
            segment(
              backend.display_name(),
              move || terminal_backend.get() == backend,
              move || terminal_backend.set(backend),
            )
            .into_element()
          })),
      ))
      .child(stacked(
        "滚动历史行数",
        text_input("10000")
          .h(px(30.0))
          .value(scrolling_history)
          .on_change(move |text: &str| scrolling_history.set(text.to_owned())),
      ))
      .child(stacked(
        "文本编辑器",
        text_input("留空 = 系统默认")
          .h(px(30.0))
          .value(text_editor)
          .on_change(move |text: &str| text_editor.set(text.to_owned())),
      ))
      .child(check_row("⌥ 作为 Alt", option_as_alt))
      .child(note("macOS 上把 ⌥ 当 Alt 发送；Linux/Windows 的 ⌥ 本来就是 Alt。"))
      .into_element(),
    SettingsSection::NewSession => view()
      .flex_col()
      .gap_3()
      .child(page_title("新会话"))
      .child(stacked(
        "默认 Shell",
        text_input("留空 = 系统登录 Shell")
          .h(px(30.0))
          .value(local_shell)
          .on_change(move |text: &str| local_shell.set(text.to_owned())),
      ))
      .child(stacked(
        "默认工作目录",
        text_input("留空 = 家目录")
          .h(px(30.0))
          .value(local_workdir)
          .on_change(move |text: &str| local_workdir.set(text.to_owned())),
      ))
      .into_element(),
    SettingsSection::Sessions => view()
      .flex_col()
      .gap_3()
      .child(page_title("会话记录"))
      .child(check_row("关闭后恢复会话内容", restore_scrollback))
      .child(note("开启后本地会话的滚动历史写入磁盘，重启时自动恢复。"))
      .child(note("Agent 恢复开关在 Agent hooks 页。"))
      .into_element(),
    SettingsSection::Hooks => view()
      .flex_col()
      .gap_3()
      .child(page_title("Agent hooks"))
      .child(check_row("重启后提示恢复 Agent 会话", restore_agent))
      .child(note(
        "只记录 Agent 自己的 resume 命令，不保存对话内容；检测到安装只作提示，安装/卸载均由这里显式执行。",
      ))
      .child(
        view()
          .flex_row()
          .items_center()
          .gap_2()
          .child(
            view()
              .h(px(24.0))
              .px_2()
              .items_center()
              .justify_center()
              .rounded(px(4.0))
              .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
              .on_press(move || {
                let outcomes = agent_hook_install::install_detected();
                let failed = outcomes.iter().filter(|outcome| outcome.is_failed()).count();
                hook_message.set(Some(if failed == 0 {
                  format!("已安装 {} 个 Agent hooks", outcomes.len())
                } else {
                  format!("安装失败：{failed} 个")
                }));
                hook_statuses.set(agent_hook_install::status_all());
                hook_detected.set(agent_hook_install::detected_tools());
              })
              .child(
                text("安装/修复全部")
                  .text_size(px(10.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
              ),
          )
          .child(
            view()
              .h(px(24.0))
              .px_2()
              .items_center()
              .justify_center()
              .rounded(px(4.0))
              .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
              .on_press(move || {
                let outcomes = agent_hook_install::uninstall_all();
                hook_message.set(Some(format!("已卸载 {} 个 Agent hooks", outcomes.len())));
                hook_statuses.set(agent_hook_install::status_all());
                hook_detected.set(agent_hook_install::detected_tools());
              })
              .child(
                text("卸载全部")
                  .text_size(px(10.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
              ),
          )
          .child(
            view()
              .h(px(24.0))
              .px_2()
              .items_center()
              .justify_center()
              .rounded(px(4.0))
              .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
              .on_press(move || {
                hook_statuses.set(agent_hook_install::status_all());
                hook_detected.set(agent_hook_install::detected_tools());
                hook_message.set(None);
              })
              .child(
                text("刷新")
                  .text_size(px(10.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
              ),
          )
          .child(dynamic(move || match hook_message.get() {
            Some(message) => text(message.clone())
              .text_size(px(10.0))
              .text_color(move || {
                if message.contains("失败") {
                  color(zhimaterm_ui::theme::tokens().danger_text)
                } else {
                  color(zhimaterm_ui::theme::tokens().success)
                }
              })
              .into_element(),
            None => view().into_element(),
          })),
      )
      .child(dynamic(move || {
        let detected = hook_detected.get();
        view()
          .flex_col()
          .gap_2()
          .children(hook_statuses.get().into_iter().map(|status| {
            let is_detected = detected.contains(&status.tool);
            hook_row(status, is_detected, hook_statuses, hook_detected, hook_message)
          }))
          .into_element()
      }))
      .into_element(),
  });

  let apply_form: Rc<dyn Fn()> = Rc::new(move || {
    let result = (|| -> Result<(), String> {
      let size = settings::validate_font_size(&font_size.get())?;
      let ui_size = settings::validate_ui_font_size(&ui_font_size.get())?;
      let history = settings::validate_scrolling_history(&scrolling_history.get())?;
      let shell = settings::validate_local_shell(&local_shell.get())?;
      let workdir = settings::validate_local_workdir(&local_workdir.get())?;
      let editor = settings::validate_text_editor(&text_editor.get())?;
      let _ = settings::validate_font_features(&features_text.get())?;
      let family = font_family.get();
      let edited = SettingsValues {
        font_family: if family.trim().is_empty() {
          existing.font_family.clone().unwrap_or_else(|| "Menlo".to_owned())
        } else {
          family
        },
        font_size: size,
        font_ligatures: ligature_on.get(),
        font_features: features_text.get(),
        ui_font_family: {
          let family = ui_font_family.get();
          (!family.trim().is_empty()).then_some(family)
        },
        ui_font_size: ui_size,
        scrolling_history: history,
        local_shell: shell,
        local_workdir: workdir,
        option_as_alt: option_as_alt.get(),
        terminal_backend: terminal_backend.get(),
        text_editor: editor,
        restore_scrollback: restore_scrollback.get(),
        restore_agent_sessions: restore_agent.get(),
        powershell_cwd_integration: existing.powershell_cwd_integration_or_default(),
      };
      apply_state.apply_settings(&edited)
    })();
    match result {
      Ok(()) => error.set(None),
      Err(message) => error.set(Some(message)),
    }
  });
  let enter_apply = apply_form.clone();
  on_key_with(
    "enter",
    nsh_core::element::KeyOptions {
      when: nsh_core::keymap::When::Always,
      ..Default::default()
    },
    move |_| enter_apply(),
  );
  let defaults = crate::settings::Settings::default();
  let reset_defaults = defaults.clone();
  let reset_error = error;
  let reset = move || {
    match section.get() {
      SettingsSection::Fonts => {
        font_family.set("Menlo".to_owned());
        font_size.set(reset_defaults.font_size_or_default().to_string());
        ui_font_family.set(String::new());
        ui_font_size.set(reset_defaults.ui_font_size_or_default().to_string());
        ligature_on.set(true);
        features_text.set(String::new());
      }
      SettingsSection::Terminal => {
        terminal_backend.set(reset_defaults.terminal_backend_or_default());
        option_as_alt.set(false);
        scrolling_history.set(reset_defaults.scrolling_history_or_default().to_string());
        text_editor.set(String::new());
      }
      SettingsSection::NewSession => {
        local_shell.set(String::new());
        local_workdir.set(String::new());
      }
      SettingsSection::Sessions => restore_scrollback.set(false),
      SettingsSection::Hooks => restore_agent.set(true),
    }
    reset_error.set(None);
  };

  let actions = view()
    .flex_row()
    .items_center()
    .gap_2()
    .child(primary_button("应用 ↵", {
      let apply = apply_form.clone();
      move || apply()
    }))
    .child(secondary_button("打开设置文件", move || {
      let path = open_state
        .settings
        .borrow()
        .file_path()
        .map(std::path::Path::to_path_buf);
      if let Some(path) = path {
        spawn(async move {
          if let Err(error) = nsh_core::element::open_path(path).await {
            log::warn!(target: "zhimaterm_app", "settings.open_file_failed error={error}");
          }
        });
      }
    }))
    .child(view().flex_1())
    .child(secondary_button("取消 esc", move || {
      close_state.modal.set(Modal::None)
    }));
  let reset_section = secondary_button("恢复本页默认", reset);

  overlay(
    {
      let state = state.clone();
      move || state.modal.set(Modal::None)
    },
    view()
      .test_id("settings-card")
      .w(px(760.0))
      .max_w(Percentage(92.0))
      .h(px(620.0))
      .max_h(Percentage(90.0))
      .flex_col()
      .rounded(px(8.0))
      .border_1()
      .border_color(move || color(zhimaterm_ui::theme::tokens().border_default))
      .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
      .child(
        view()
          .flex_none()
          .h(px(48.0))
          .flex_row()
          .items_center()
          .px_4()
          .border_b_1()
          .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
          .child(
            text("设置")
              .text_size(px(13.0))
              .font_weight(FontWeight::SEMIBOLD)
              .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
          ),
      )
      .child(dynamic({
        let state = state.clone();
        move || match state.settings_error.get() {
          Some(error) => view()
            .px_4()
            .py_2()
            .child(banner(format!("保存的设置不可用：{error}"), true))
            .into_element(),
          None => view().into_element(),
        }
      }))
      .child(
        view()
          .test_id("settings-body")
          .flex_1()
          .min_h(px(0.0))
          .flex_row()
          .child(nav)
          .child(
            scroll()
              .flex_1()
              .min_h(px(0.0))
              .child(view().p_5().flex_col().gap_3().child(page).child(dynamic(move || {
                match error.get() {
                  Some(message) => text(message)
                    .text_size(px(10.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text))
                    .into_element(),
                  None => view().into_element(),
                }
              }))),
          ),
      )
      .child(
        view()
          .flex_none()
          .h(px(48.0))
          .flex_row()
          .items_center()
          .px_4()
          .border_t_1()
          .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
          .child(dynamic(move || match error.get() {
            Some(message) => text(message)
              .text_size(px(10.0))
              .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text))
              .into_element(),
            None => view().into_element(),
          }))
          .child(view().flex_1())
          .child(actions),
      ),
  )
}

fn selected_section(section: Signal<SettingsSection>, item: SettingsSection) -> bool {
  section.get() == item
}

fn page_title(label: &'static str) -> AnyElement {
  text(label)
    .text_size(px(14.0))
    .font_weight(FontWeight::SEMIBOLD)
    .text_color(move || color(zhimaterm_ui::theme::tokens().fg))
    .into_element()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectView {
  List,
  Edit,
}

#[derive(Clone, Copy)]
struct ConnectFields {
  view: Signal<ConnectView>,
  host: Signal<String>,
  port: Signal<String>,
  user: Signal<String>,
  password: Signal<String>,
  key_path: Signal<String>,
  key_passphrase: Signal<String>,
  use_agent: Signal<bool>,
  name: Signal<String>,
  editing: Signal<Option<String>>,
  saved: Signal<Vec<SavedConnection>>,
  error: Signal<Option<String>>,
  store_error: Signal<Option<String>>,
}

fn text_action(label: &'static str, tint: fn() -> AdaptiveColor, on_press: impl Fn() + 'static) -> impl IntoElement {
  view()
    .h(px(22.0))
    .px(px(6.0))
    .items_center()
    .justify_center()
    .rounded(px(4.0))
    .hover(move |s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_row_hover)))
    .on_press(on_press)
    .child(text(label).text_size(px(10.0)).text_color(tint))
}

fn connect_list_body(state: Rc<AppState>, fields: ConnectFields) -> AnyElement {
  let items = fields.saved.get();
  if let Some(message) = fields.store_error.get() {
    return view()
      .p_2()
      .child(
        text(format!("保存的连接不可用：{message}"))
          .text_size(px(10.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
      )
      .into_element();
  }
  let body = if items.is_empty() {
    view()
      .h(px(320.0))
      .items_center()
      .justify_center()
      .gap_1()
      .flex_col()
      .child(
        text("还没有保存的连接")
          .text_size(px(12.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
      )
      .child(
        text("点「新建连接」添加第一条")
          .text_size(px(10.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
      )
      .into_element()
  } else {
    view()
      .flex_col()
      .gap(px(2.0))
      .p(px(4.0))
      .children(items.into_iter().map(|connection| {
        let connect_state = state.clone();
        let edit_state = state.clone();
        let delete_state = state.clone();
        let connection_for_connect = connection.clone();
        let connection_for_edit = connection.clone();
        let id_for_delete = connection.id.clone();
        let saved = fields.saved;
        let edit_fields = fields;
        view()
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
                  .text_size(px(11.0))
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
                .text_size(px(9.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
              ),
          )
          .child(text_action(
            "连接",
            || color(zhimaterm_ui::theme::tokens().accent),
            move || match connect_state.connect_saved(&connection_for_connect) {
              Ok(()) => connect_state.modal.set(Modal::None),
              Err(message) => connect_state.set_toast(message),
            },
          ))
          .child(text_action(
            "编辑",
            || color(zhimaterm_ui::theme::tokens().fg_secondary),
            move || {
              edit_fields.host.set(connection_for_edit.host.clone());
              edit_fields.port.set(connection_for_edit.port.to_string());
              edit_fields.user.set(connection_for_edit.user.clone());
              edit_fields.password.set(String::new());
              edit_fields.key_passphrase.set(String::new());
              edit_fields
                .key_path
                .set(connection_for_edit.credentials.key_path.clone().unwrap_or_default());
              edit_fields.use_agent.set(connection_for_edit.credentials.use_agent);
              edit_fields
                .name
                .set(connection_for_edit.name.clone().unwrap_or_default());
              edit_fields.editing.set(Some(connection_for_edit.id.clone()));
              edit_fields.view.set(ConnectView::Edit);
              edit_state.saved_rev.update(|rev| *rev += 1);
            },
          ))
          .child(text_action(
            "删除",
            || color(zhimaterm_ui::theme::tokens().danger_text),
            move || match delete_state.remove_saved(&id_for_delete) {
              Ok(()) => saved.set(delete_state.saved_connections()),
              Err(message) => delete_state.set_toast(message),
            },
          ))
          .into_element()
      }))
      .into_element()
  };
  scroll().test_id("connect-list").h(px(360.0)).child(body).into_element()
}

fn connect_edit_body(fields: ConnectFields) -> AnyElement {
  let error = fields.error;
  view()
    .h(px(360.0))
    .flex_col()
    .gap_2()
    .child(stacked(
      "名称",
      text_input("可选")
        .value(fields.name)
        .on_change(move |text: &str| fields.name.set(text.to_owned())),
    ))
    .child(stacked(
      "主机",
      text_input("example.com")
        .auto_focus(true)
        .value(fields.host)
        .on_change(move |text: &str| fields.host.set(text.to_owned())),
    ))
    .child(
      view()
        .flex_row()
        .gap_2()
        .child(half(stacked(
          "端口",
          text_input("22")
            .value(fields.port)
            .on_change(move |text: &str| fields.port.set(text.to_owned())),
        )))
        .child(half(stacked(
          "用户",
          text_input("root")
            .value(fields.user)
            .on_change(move |text: &str| fields.user.set(text.to_owned())),
        ))),
    )
    .child(stacked(
      "密码",
      text_input("可选；保存时写入钥匙串")
        .masked(true)
        .value(fields.password)
        .on_change(move |text: &str| fields.password.set(text.to_owned())),
    ))
    .child(stacked(
      "私钥",
      text_input("可选，绝对路径或 ~/…")
        .value(fields.key_path)
        .on_change(move |text: &str| fields.key_path.set(text.to_owned())),
    ))
    .child(stacked(
      "私钥口令",
      text_input("可选")
        .masked(true)
        .value(fields.key_passphrase)
        .on_change(move |text: &str| fields.key_passphrase.set(text.to_owned())),
    ))
    .child(check_row("使用本地 ssh-agent", fields.use_agent))
    .child(dynamic(move || match error.get() {
      Some(message) => text(message)
        .text_size(px(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text))
        .into_element(),
      None => view().into_element(),
    }))
    .into_element()
}

#[component]
fn ConnectModal() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let fields = ConnectFields {
    view: signal(ConnectView::List),
    host: signal(String::new()),
    port: signal("22".to_owned()),
    user: signal(String::new()),
    password: signal(String::new()),
    key_path: signal(String::new()),
    key_passphrase: signal(String::new()),
    use_agent: signal(true),
    name: signal(String::new()),
    editing: signal(None::<String>),
    saved: signal(state.saved_connections()),
    error: signal(None),
    store_error: signal(state.saved_error()),
  };
  let close_state = state.clone();
  let content_state = state.clone();
  let action_state = state.clone();

  let content = dynamic(move || match fields.view.get() {
    ConnectView::List => connect_list_body(content_state.clone(), fields),
    ConnectView::Edit => connect_edit_body(fields),
  });

  let actions = dynamic(move || match fields.view.get() {
    ConnectView::List => view()
      .flex_row()
      .items_center()
      .gap_2()
      .child(primary_button("新建连接", move || {
        fields.view.set(ConnectView::Edit);
        fields.host.set(String::new());
        fields.port.set("22".to_owned());
        fields.user.set(String::new());
        fields.password.set(String::new());
        fields.key_path.set(String::new());
        fields.key_passphrase.set(String::new());
        fields.use_agent.set(true);
        fields.name.set(String::new());
        fields.editing.set(None);
        fields.error.set(None);
      }))
      .child(secondary_button("关闭", {
        let state = close_state.clone();
        move || state.modal.set(Modal::None)
      }))
      .into_element(),
    ConnectView::Edit => {
      let state = action_state.clone();
      let save_state = state.clone();
      let connect_state = state.clone();
      let save_fields = fields;
      let connect_fields = fields;
      view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(secondary_button("返回列表", move || {
          fields.view.set(ConnectView::List)
        }))
        .child(secondary_button("仅连接", {
          let state = connect_state.clone();
          let fields = fields;
          move || match zhimaterm_connections::connect::parse_target(
            &fields.host.get(),
            &fields.port.get(),
            &fields.user.get(),
          ) {
            Ok((host, port, user)) => {
              let name = fields.name.get();
              state.open_ssh(
                (!name.trim().is_empty()).then_some(name),
                host,
                port,
                user,
                (!fields.password.get().is_empty()).then(|| fields.password.get()),
                (!fields.key_path.get().trim().is_empty()).then(|| fields.key_path.get()),
                (!fields.key_passphrase.get().is_empty()).then(|| fields.key_passphrase.get()),
                fields.use_agent.get(),
                None,
              );
              state.modal.set(Modal::None);
            }
            Err((_, message)) => fields.error.set(Some(message)),
          }
        }))
        .child(secondary_button("仅保存", move || {
          match save_state.save_connection(
            save_fields.editing.get(),
            Some(save_fields.name.get()).filter(|name| !name.trim().is_empty()),
            &save_fields.host.get(),
            &save_fields.port.get(),
            &save_fields.user.get(),
            &save_fields.password.get(),
            &save_fields.key_path.get(),
            save_fields.use_agent.get(),
          ) {
            Ok(_) => {
              save_fields.saved.set(save_state.saved_connections());
              save_fields.view.set(ConnectView::List);
            }
            Err(message) => save_fields.error.set(Some(message)),
          }
        }))
        .child(primary_button("保存并连接", move || {
          match connect_state.save_connection(
            connect_fields.editing.get(),
            Some(connect_fields.name.get()).filter(|name| !name.trim().is_empty()),
            &connect_fields.host.get(),
            &connect_fields.port.get(),
            &connect_fields.user.get(),
            &connect_fields.password.get(),
            &connect_fields.key_path.get(),
            connect_fields.use_agent.get(),
          ) {
            Ok(id) => {
              if let Some(connection) = connect_state.saved_connections().into_iter().find(|item| item.id == id) {
                let password = connect_fields.password.get();
                let passphrase = connect_fields.key_passphrase.get();
                match connect_state.connect_saved_with_password(
                  &connection,
                  (!password.is_empty()).then_some(password),
                  (!passphrase.is_empty()).then_some(passphrase),
                ) {
                  Ok(()) => connect_state.modal.set(Modal::None),
                  Err(message) => connect_fields.error.set(Some(message)),
                }
              }
            }
            Err(message) => connect_fields.error.set(Some(message)),
          }
        }))
        .into_element()
    }
  });

  overlay(
    {
      let state = state.clone();
      move || state.modal.set(Modal::None)
    },
    view()
      .w(px(600.0))
      .items_center()
      .flex_col()
      .child(modal_card("SSH 连接", content, actions)),
  )
}

#[component]
fn ShortcutsModal() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let rows = shortcut_reference();
  let content = view()
    .flex_col()
    .gap_2()
    .child(section("应用级"))
    .children(
      rows
        .iter()
        .filter(|row| row.scope == Scope::App)
        .map(|row| shortcut_row(row.description, row.keys.clone())),
    )
    .child(section("终端级"))
    .children(
      rows
        .iter()
        .filter(|row| row.scope == Scope::Terminal)
        .map(|row| shortcut_row(row.description, row.keys.clone())),
    );
  overlay(
    {
      let state = state.clone();
      move || state.modal.set(Modal::None)
    },
    modal_card(
      "快捷键",
      scroll().max_h(px(420.0)).child(content),
      secondary_button("关闭", move || state.modal.set(Modal::None)),
    ),
  )
}

fn shortcut_row(description: &'static str, keys: String) -> AnyElement {
  view()
    .flex_row()
    .items_center()
    .justify_between()
    .gap_2()
    .child(
      text(description)
        .text_size(px(11.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
    )
    .child(
      view()
        .px(px(5.0))
        .h(px(18.0))
        .items_center()
        .justify_center()
        .rounded(px(3.0))
        .bg(move || color(zhimaterm_ui::theme::tokens().bg_badge))
        .child(text(keys).text_color(move || color(zhimaterm_ui::theme::tokens().fg_badge))),
    )
    .into_element()
}

fn hook_row(
  status: HookIntegrationStatus,
  detected: bool,
  statuses: Signal<Vec<HookIntegrationStatus>>,
  detected_tools: Signal<Vec<AgentHookTool>>,
  message: Signal<Option<String>>,
) -> AnyElement {
  let tool = status.tool;
  let state_text = match &status.state {
    HookInstallState::NotInstalled => "未安装".to_owned(),
    HookInstallState::Installed => "已安装".to_owned(),
    HookInstallState::Partial { missing } => format!("部分安装（缺 {}）", missing.join("、")),
    HookInstallState::Conflict(reason) => format!("配置冲突：{reason}"),
  };
  let installed = matches!(
    status.state,
    HookInstallState::Installed | HookInstallState::Partial { .. }
  );
  let action_state = statuses;
  let action_detected = detected_tools;
  let action_message = message;
  view()
    .flex_row()
    .items_center()
    .gap_2()
    .p(px(8.0))
    .rounded(px(5.0))
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
    .child(
      view()
        .flex_1()
        .min_w(px(0.0))
        .flex_col()
        .child(
          view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
              text(tool.label())
                .text_size(px(11.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
            )
            .child(
              text(if detected { "已检测" } else { "未检测到" })
                .text_size(px(9.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            ),
        )
        .child(
          text(state_text)
            .text_size(px(9.0))
            .text_color(move || match &status.state {
              HookInstallState::Installed => color(zhimaterm_ui::theme::tokens().success),
              HookInstallState::Partial { .. } => color(zhimaterm_ui::theme::tokens().warn),
              HookInstallState::Conflict(_) => color(zhimaterm_ui::theme::tokens().danger_text),
              HookInstallState::NotInstalled => color(zhimaterm_ui::theme::tokens().fg_muted),
            }),
        )
        .child(
          text(status.path.display().to_string())
            .number_of_lines(1)
            .text_size(px(8.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_dim)),
        ),
    )
    .child(
      view()
        .h(px(24.0))
        .px_2()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .bg(move || color(zhimaterm_ui::theme::tokens().bg_input))
        .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_hover)))
        .on_press(move || {
          let outcome = if installed {
            agent_hook_install::uninstall_one(tool)
          } else {
            agent_hook_install::install_one(tool)
          };
          action_message.set(Some(outcome.message()));
          action_state.set(agent_hook_install::status_all());
          action_detected.set(agent_hook_install::detected_tools());
        })
        .child(
          text(if installed { "卸载" } else { "安装" })
            .text_size(px(10.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
        ),
    )
    .into_element()
}

fn theme_modal(state: Rc<AppState>) -> AnyElement {
  let close_state = state.clone();
  let names = zhimaterm_ui::theme::names();
  nsh_core::element::overlay()
    .inset_0()
    .child(
      view()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_0()
        .on_press(move || close_state.modal.set(Modal::None)),
    )
    .child(
      view()
        .test_id("theme-panel")
        .absolute()
        .top(px(38.0))
        .right(px(12.0))
        .w(px(250.0))
        .h(px(520.0))
        .flex_col()
        .rounded(px(7.0))
        .border_1()
        .border_color(move || color(zhimaterm_ui::theme::tokens().border_default))
        .bg(move || color(zhimaterm_ui::theme::tokens().bg_focus))
        .child(
          scroll()
            .flex_1()
            .min_h(px(0.0))
            .child(
              view()
                .flex_col()
                .p_1()
                .gap_0p5()
                .children(names.into_iter().map(|name| {
                  let state = state.clone();
                  let scheme = zhimaterm_base::theme::builtin(name)
                    .map(|theme| theme.scheme)
                    .unwrap_or_else(|| zhimaterm_base::theme::default_theme().scheme);
                  view()
                    .h(px(28.0))
                    .px_2()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .rounded(px(4.0))
                    .role(nsh_core::AccessibilityRole::Button)
                    .label(name)
                    .accessibility_state(move || nsh_core::AccessibilityState {
                      selected: zhimaterm_ui::theme::name() == name,
                      ..nsh_core::AccessibilityState::default()
                    })
                    .bg(move || {
                      if zhimaterm_ui::theme::name() == name {
                        color(zhimaterm_ui::theme::tokens().bg_row_hover)
                      } else {
                        AdaptiveColor::TRANSPARENT
                      }
                    })
                    .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_hover)))
                    .on_press(move || {
                      if let Err(error) = state.set_theme_name(name) {
                        state.settings_error.set(Some(format!("主题已切换，但{error}")));
                      }
                    })
                    .child(
                      view()
                        .w(px(24.0))
                        .h(px(14.0))
                        .flex_none()
                        .flex_row()
                        .overflow_hidden()
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(move || color(zhimaterm_ui::theme::tokens().border_control))
                        .child(view().flex_1().h_full().bg(move || color(scheme.background)))
                        .child(view().flex_1().h_full().bg(move || color(scheme.foreground)))
                        .child(
                          view()
                            .flex_1()
                            .h_full()
                            .bg(move || color(scheme.ui_accent.unwrap_or(scheme.cursor))),
                        ),
                    )
                    .child(
                      text(name)
                        .flex_1()
                        .text_size(px(11.0))
                        .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
                    )
                    .child(view().size(px(5.0)).rounded(px(2.5)).bg(move || {
                      if zhimaterm_ui::theme::name() == name {
                        color(zhimaterm_ui::theme::tokens().accent)
                      } else {
                        AdaptiveColor::TRANSPARENT
                      }
                    }))
                    .into_element()
                })),
            ),
        ),
    )
    .into_element()
}

fn history_modal(state: Rc<AppState>, id: usize) -> AnyElement {
  let Some(entry) = state.entry_by_id(id) else {
    return view().into_element();
  };
  if let Ok(mut history) = entry.history.try_borrow_mut() {
    history.mark_seen();
  }
  let history_entry = entry.clone();
  let content = dynamic(move || {
    let _ = history_entry.history_rev.get();
    let tokens = zhimaterm_ui::theme::tokens();
    let rows: Vec<(String, String, String, u32)> = {
      let history = history_entry.history.borrow();
      history
        .entries()
        .map(|task| {
          (
            state_marker(&task.state).to_owned(),
            task.outcome_text().to_owned(),
            zhimaterm_recording::history::finished_time(task.finished_at),
            zhimaterm_recording::history::state_color(&tokens, &task.state),
          )
        })
        .collect()
    };
    if rows.is_empty() {
      return view()
        .min_h(px(140.0))
        .items_center()
        .justify_center()
        .child(
          text("还没有操作记录")
            .text_size(px(11.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
        )
        .into_element();
    }
    view()
      .flex_col()
      .gap_2()
      .children(rows.into_iter().map(|(mark, text_value, time, tint)| {
        view()
          .flex_row()
          .items_center()
          .gap_2()
          .child(text(mark).text_size(px(10.0)).text_color(move || color(tint)))
          .child(
            text(text_value)
              .flex_1()
              .text_size(px(10.0))
              .text_color(move || color(tint)),
          )
          .child(
            text(time)
              .text_size(px(10.0))
              .text_color(move || color(zhimaterm_ui::theme::tokens().fg_dim)),
          )
          .into_element()
      }))
      .into_element()
  });
  let close_state = state.clone();
  overlay(
    {
      let state = state.clone();
      move || state.modal.set(Modal::None)
    },
    modal_card(
      "操作记录",
      scroll().max_h(px(360.0)).child(content),
      secondary_button("关闭", move || close_state.modal.set(Modal::None)),
    ),
  )
}

fn trust_modal(state: Rc<AppState>, id: usize) -> AnyElement {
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
      .text_size(px(11.0))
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

fn password_modal(state: Rc<AppState>, id: usize) -> AnyElement {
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
            .text_size(px(11.0))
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

fn confirm_close(state: Rc<AppState>, tab: usize, pane: Option<crate::workspace::PaneId>) -> AnyElement {
  let close_state = state.clone();
  let action_state = state.clone();
  let sources = state
    .tabs
    .get()
    .into_iter()
    .find(|item| item.id == tab)
    .map(|item| item.confirmation_sources(pane))
    .unwrap_or_default();
  let reason = "关闭会断开远端会话，或终止仍在运行的程序。";
  overlay(
    {
      let state = state.clone();
      move || state.modal.set(Modal::None)
    },
    modal_card(
      "关闭会话",
      view()
        .flex_col()
        .gap_2()
        .child(
          text(match pane {
            Some(_) => format!("关闭这个分屏格。{reason}"),
            None => format!("关闭标签及其中的全部格。{reason}"),
          })
          .text_size(px(11.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
        )
        .children(sources.into_iter().map(|source| {
          text(source)
            .text_size(px(10.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg))
            .into_element()
        })),
      view()
        .gap_2()
        .flex_row()
        .child(secondary_button("取消", move || close_state.modal.set(Modal::None)))
        .child(primary_button("关闭", move || {
          if let Some(pane) = pane {
            action_state.close_pane(tab, pane);
          } else {
            action_state.close_tab(tab);
          }
          action_state.modal.set(Modal::None);
        })),
    ),
  )
}

fn field_info(label: &'static str, value: String) -> AnyElement {
  view()
    .flex_row()
    .gap_2()
    .child(
      text(label)
        .w(px(70.0))
        .flex_none()
        .text_size(px(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .child(
      text(value)
        .flex_1()
        .text_size(px(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
    )
    .into_element()
}

#[allow(dead_code)]
fn unused(icon: &'static str) -> impl IntoElement {
  icon_button(icon, "unused", || {})
}
