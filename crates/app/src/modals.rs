//! 模态层：设置、SSH 连接、快捷键、信任/密码询问、操作记录与关闭确认。
//!
//! 模态只读取外壳状态，写动作一律回 [`AppState`]；表单草稿由模态自持
//! （ADR-072）。遮罩与卡片是两个并列层，点卡片不会穿透到遮罩。

use std::path::PathBuf;
use std::rc::Rc;

use nsh_base::{SelectEntry, SelectEvent, SelectItem, select};
use nsh_core::element::ImageSrc;
use nsh_core::file_dialog::OpenDialog;
use nsh_core::prelude::*;
use zhimaterm_base::format::human_bytes;
use zhimaterm_base::input::{Scope, shortcut_reference};
use zhimaterm_connections::connect::{
  MergeOutcome, expand_home, merge_field, parse_target, split_destination, split_jump_target,
};
use zhimaterm_connections::connections::{SavedConnection, SavedCredentials, SavedForward, SavedJump};
use zhimaterm_connections::forward_rules::{ForwardKind, build_flow, saved_forward};
use zhimaterm_recording::history::state_marker;
use zhimaterm_session::agent_hook::AgentHookTool;
use zhimaterm_session::agent_hook_install::{self, HookInstallState, HookIntegrationStatus};
use zhimaterm_session::{ForwardRule, SshAuth, SshJump, SshTarget};
use zhimaterm_terminal::backend::BackendKind;
use zhimaterm_ui::scale::ui_text;
use zhimaterm_ui::widgets::{
  SELECT_ITEM_CLASS, banner, chip_button, color, empty_state_panel, error_text, floating_card, h_divider, info_hint,
  key_badge, kv_row, modal_card, modal_card_sized, note, primary_button, scroll_area, secondary_button, section_label,
  segment, select_popup_style, text_input, v_divider,
};

use crate::icons;
use crate::settings::{self, SettingsValues};
use crate::state::{AppState, ConnectView, Modal, RemoteRow, WslView};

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
    Modal::WslManager => wsl_manager_modal().into_element(),
    Modal::ForwardForm(entry) => forward_form_modal().entry(entry).into_element(),
    Modal::RenameTab(tab) => rename_tab_modal().tab(tab).into_element(),
    Modal::SftpRename { entry, row } => sftp_rename_modal(state.clone(), entry, row),
    Modal::SftpMkdir { entry } => sftp_mkdir_modal(state.clone(), entry),
    Modal::SftpDelete { entry, row } => sftp_delete_modal(state.clone(), entry, row),
    Modal::ConfirmClose { tab, pane } => confirm_close(state.clone(), tab, pane),
  })
}

/// 模态遮罩：ui 的 backdrop（遮罩 + 居中卡片），点遮罩关闭。
fn overlay(close: impl Fn() + 'static, card: impl IntoElement) -> AnyElement {
  zhimaterm_ui::widgets::backdrop(close, card).into_element()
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

fn field_label(label: &'static str) -> AnyElement {
  text(label)
    .text_size(ui_text(10.0))
    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
    .into_element()
}

/// 标签后的说明按钮与复选框行等通用件统一走 `zhimaterm-ui::widgets`
/// （info_hint / check_row）；说明卡外观与 GPUI 基线一致（ADR-071 修订）。
fn stacked(label: &'static str, control: impl IntoElement) -> AnyElement {
  view()
    .flex_col()
    .gap(px(4.0))
    .child(field_label(label))
    .child(control)
    .into_element()
}

fn stacked_hint(label: &'static str, hint: impl Into<SharedString>, control: impl IntoElement) -> AnyElement {
  view()
    .flex_col()
    .gap(px(4.0))
    .child(
      view()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .child(field_label(label))
        .child(info_hint(format!("「{label}」的说明"), hint)),
    )
    .child(control)
    .into_element()
}

fn half(control: impl IntoElement) -> AnyElement {
  view().flex_1().min_w(px(0.0)).child(control).into_element()
}

fn check_row(label: &'static str, value: Signal<bool>) -> AnyElement {
  zhimaterm_ui::widgets::check_row(label, move || value.get(), move || value.update(|on| *on = !*on), None)
}

fn check_row_hint(label: &'static str, value: Signal<bool>, hint: impl Into<SharedString>) -> AnyElement {
  zhimaterm_ui::widgets::check_row(
    label,
    move || value.get(),
    move || value.update(|on| *on = !*on),
    Some(hint.into()),
  )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsSelect {
  TerminalFont,
  UiFont,
  Shell,
  Editor,
}

/// 设置页下拉的触发器：与文本输入同高同边框，宽度吃满表单列。
fn select_trigger(label: impl Fn() -> String + 'static) -> View {
  view()
    .w_full()
    .h(px(30.0))
    .px_2()
    .flex_row()
    .items_center()
    .justify_between()
    .gap_2()
    .rounded(px(5.0))
    .border_1()
    .border_color(move || color(zhimaterm_ui::theme::tokens().border_control))
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_input))
    .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_row_hover)))
    .child(
      text(label)
        .text_size(ui_text(12.0))
        .number_of_lines(1)
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
    )
    .child(
      svg(ImageSrc::svg_markup(crate::icons::CHEVRON_DOWN))
        .size(px(10.0))
        .pointer_events(PointerEvents::None)
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
}

/// 受控下拉：值用候选下标字符串，四个下拉共享 `open`，同一时间只开一个。
#[allow(clippy::too_many_arguments)]
fn settings_select(
  items: Vec<SelectItem>,
  selected: Signal<usize>,
  open: Signal<Option<SettingsSelect>>,
  kind: SettingsSelect,
  app: Rc<AppState>,
  placeholder: &'static str,
  preview: bool,
  skip_first_preview: bool,
) -> impl IntoElement {
  let titles: Rc<Vec<String>> = Rc::new(items.iter().map(|item| item.title.to_string()).collect());
  let trigger_titles = titles.clone();
  let close_app = app.clone();
  let empty = items.is_empty();
  select()
    .test_id(match kind {
      SettingsSelect::TerminalFont => "settings-terminal-font",
      SettingsSelect::UiFont => "settings-ui-font",
      SettingsSelect::Shell => "settings-shell",
      SettingsSelect::Editor => "settings-editor",
    })
    .w_full()
    .accessibility_label(match kind {
      SettingsSelect::TerminalFont => "终端字体",
      SettingsSelect::UiFont => "界面字体",
      SettingsSelect::Shell => "默认 Shell",
      SettingsSelect::Editor => "文本编辑器",
    })
    .placeholder(placeholder)
    .disabled(empty)
    .popup_style(select_popup_style)
    .item_class(SELECT_ITEM_CLASS)
    .items(items)
    .value(move || Some(SharedString::from(selected.get().to_string())))
    .open(move || Some(open.get() == Some(kind)))
    .on_open_change(move |event: &SelectEvent| {
      if let SelectEvent::OpenChange(next, _) = event {
        open.set(next.then_some(kind));
        close_app.settings_dropdown_open.set(*next);
      }
    })
    .on_change(move |value: &Option<SharedString>| {
      let Some(value) = value else {
        return;
      };
      if let Ok(index) = value.parse::<usize>() {
        selected.set(index);
      }
    })
    .render_item(move |entry: &SelectEntry| {
      let mut row = text(entry.title.clone()).text_size(ui_text(12.0));
      if preview && !(skip_first_preview && entry.index == 0) {
        row = row.font_family(entry.title.clone());
      }
      row
    })
    .trigger(select_trigger(move || {
      trigger_titles
        .get(selected.get())
        .cloned()
        .unwrap_or_else(|| placeholder.to_owned())
    }))
}

/// Shell/编辑器候选的三态下拉项：系统默认、候选、自定义。
fn registry_items(labels: impl IntoIterator<Item = String>) -> Vec<SelectItem> {
  let labels: Vec<String> = labels.into_iter().collect();
  let mut items = Vec::with_capacity(labels.len() + 2);
  items.push(SelectItem::new("0", "系统默认"));
  for (index, label) in labels.iter().enumerate() {
    items.push(SelectItem::new((index + 1).to_string(), label.clone()));
  }
  items.push(SelectItem::new((labels.len() + 1).to_string(), "自定义…"));
  items
}

#[component]
fn SettingsModal() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let snapshot = state.settings_snapshot();
  let (ligatures, features) = snapshot.form_ligature_features();
  let section = signal(SettingsSection::Fonts);
  let font_size = signal(snapshot.font_size_or_default().to_string());
  let ui_font_size = signal(snapshot.ui_font_size_or_default().to_string());
  let scrolling_history = signal(snapshot.scrolling_history_or_default().to_string());
  let local_workdir = signal(snapshot.local_workdir.clone().unwrap_or_default());
  let option_as_alt = signal(snapshot.option_as_alt);
  let terminal_backend = signal(snapshot.terminal_backend_or_default());
  let font_candidates = zhimaterm_ui::fonts::candidates();
  let terminal_fonts = Rc::new(font_candidates.terminal.clone());
  let ui_fonts = Rc::new(font_candidates.ui.clone());
  let shell_paths = Rc::new(zhimaterm_local::shells::candidates());
  let editors = Rc::new(
    zhimaterm_local::editors::candidates()
      .into_iter()
      .map(|(kind, _)| kind)
      .collect::<Vec<_>>(),
  );
  let editor_ids = Rc::new(editors.iter().map(|kind| kind.id().to_owned()).collect::<Vec<_>>());
  let terminal_font = signal(settings::terminal_font_index(
    &terminal_fonts,
    snapshot.font_family.as_deref(),
  ));
  let ui_font = signal(settings::ui_font_index(&ui_fonts, snapshot.ui_font_family.as_deref()));
  let (shell_choice_init, shell_custom_init) =
    settings::resolve_registry_choice(&shell_paths, snapshot.local_shell.as_deref());
  let shell_choice = signal(shell_choice_init.index(shell_paths.len()));
  let shell_custom = signal(shell_custom_init);
  let (editor_choice_init, editor_custom_init) =
    settings::resolve_registry_choice(&editor_ids, snapshot.text_editor.as_deref());
  let editor_choice = signal(editor_choice_init.index(editor_ids.len()));
  let editor_custom = signal(editor_custom_init);
  let open_select = signal(None::<SettingsSelect>);
  let hook_statuses = signal(agent_hook_install::status_all());
  let hook_detected = signal(agent_hook_install::detected_tools());
  let hook_message = signal(None::<String>);
  let restore_scrollback = signal(snapshot.restore_scrollback_or_default());
  let restore_agent = signal(snapshot.restore_agent_sessions_or_default());
  let powershell_cwd = signal(snapshot.powershell_cwd_integration_or_default());
  let scrollback_dir = zhimaterm_base::config_paths::scrollback_dir().ok();
  let ligature_on = signal(ligatures);
  let features_text = signal(features);
  // 校验/应用错误单独装一个信号：不从 state.settings_error 拷贝初值（装载
  // 错误由顶部 banner 读 state 信号展示），也避免在模态体里裸读 state 信号
  // ——那会把整个设置模态挂进 ModalLayer 的外层 region，信号一变表单全重建。
  let error = signal(None::<String>);
  let close_state = state.clone();
  let apply_state = state.clone();
  let open_state = state.clone();

  let nav_state = state.clone();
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
    let nav_item_state = nav_state.clone();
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
        .on_press(move || {
          section.set(item);
          // 切页时把下拉状态一起收掉，避免回来时旧 open 值让下拉自动展开。
          open_select.set(None);
          nav_item_state.settings_dropdown_open.set(false);
        })
        .child(text(item.label()).text_size(ui_text(12.0)).text_color(move || {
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

  let page_state = state.clone();
  let page_terminal_fonts = terminal_fonts.clone();
  let page_ui_fonts = ui_fonts.clone();
  let page_shell_paths = shell_paths.clone();
  let page_editors = editors.clone();
  let page_scrollback_dir = scrollback_dir.clone();
  let page = dynamic(move || {
    let state = page_state.clone();
    let terminal_fonts = page_terminal_fonts.clone();
    let ui_fonts = page_ui_fonts.clone();
    let shell_paths = page_shell_paths.clone();
    let editors = page_editors.clone();
    let scrollback_dir = page_scrollback_dir.clone();
    match section.get() {
      SettingsSection::Fonts => {
        let ui_items: Vec<SelectItem> = std::iter::once(SelectItem::new("0", "系统默认"))
          .chain(
            ui_fonts
              .iter()
              .enumerate()
              .map(|(index, family)| SelectItem::new((index + 1).to_string(), family.clone())),
          )
          .collect();
        let terminal_items: Vec<SelectItem> = terminal_fonts
          .iter()
          .enumerate()
          .map(|(index, family)| SelectItem::new(index.to_string(), family.clone()))
          .collect();
        let empty_fonts = ui_fonts.is_empty() && terminal_fonts.is_empty();
        view()
          .flex_col()
          .gap_3()
          .child(page_title(
            "字体",
            "界面与终端的字体、字号，以及终端连字\n应用后立即生效",
          ))
          .children(empty_fonts.then(|| banner("未找到系统字体；字体选择暂不可用。", true)))
          .child(
            view()
              .flex_row()
              .gap_3()
              .child(half(stacked(
                "界面字体",
                settings_select(
                  ui_items,
                  ui_font,
                  open_select,
                  SettingsSelect::UiFont,
                  state.clone(),
                  "系统默认",
                  true,
                  true,
                ),
              )))
              .child(half(stacked_hint(
                "界面字号",
                format!(
                  "全部界面文字的字号，整体按比例缩放，不影响终端网格\n取值范围 {}–{}",
                  settings::MIN_UI_FONT_SIZE as i32,
                  settings::MAX_UI_FONT_SIZE as i32
                ),
                text_input("13")
                  .h(px(30.0))
                  .value(ui_font_size)
                  .on_change(move |text: &str| ui_font_size.set(text.to_owned())),
              ))),
          )
          .child(note(
            "界面字号只缩放文字；控件尺寸与间距保持原样（nsh 的 font_scale 口径）。",
          ))
          .child(
            view()
              .flex_row()
              .gap_3()
              .child(half(stacked(
                "终端字体",
                settings_select(
                  terminal_items,
                  terminal_font,
                  open_select,
                  SettingsSelect::TerminalFont,
                  state.clone(),
                  if terminal_fonts.is_empty() {
                    "未找到已安装的等宽字体"
                  } else {
                    "选择等宽字体"
                  },
                  true,
                  false,
                ),
              )))
              .child(half(stacked_hint(
                "终端字号",
                format!(
                  "终端网格文字的字号\n取值范围 {}–{}",
                  settings::MIN_FONT_SIZE as i32,
                  settings::MAX_FONT_SIZE as i32
                ),
                text_input("13")
                  .h(px(30.0))
                  .value(font_size)
                  .on_change(move |text: &str| font_size.set(text.to_owned())),
              ))),
          )
          .child(when(
            move || terminal_fonts.is_empty(),
            move || note("没有可选的等宽字体；应用设置前请先安装等宽字体。"),
          ))
          .child(check_row_hint(
            "连字（ligature）",
            ligature_on,
            "把 ->、!= 这类字符序列合成一个连字字形，只影响终端网格\n功能开：字体支持时显示连字\n功能关闭：逐字符显示",
          ))
          .child(stacked_hint(
            "字体特性",
            "手输 OpenType 字体特性，只作用于终端网格\n逗号分隔的 tag value 对，如 ss01 1；连字 calt 由上面的连字开关控制",
            text_input("ss01 1, zero 1")
              .h(px(30.0))
              .value(features_text)
              .on_change(move |text: &str| features_text.set(text.to_owned())),
          ))
          .child(note(
            "连字与 OpenType 特性串已保存；nsh 0.8 的文本样式暂未暴露特性入口。",
          ))
          .into_element()
      }
      SettingsSection::Terminal => view()
        .flex_col()
        .gap_3()
        .child(page_title(
          "终端",
          "终端核心、滚动历史、文本编辑器等终端行为\n已开会话立即生效，终端核心除外（只影响新会话）",
        ))
        .child(stacked_hint(
          "终端核心（仅影响新会话）",
          "终端模拟引擎\n只影响新会话",
          backend_picker(terminal_backend),
        ))
        .child(stacked_hint(
          "滚动历史行数",
          format!(
            "终端回滚保留的行数上限\n0 = 不保留，最大 {}；超过上限的行被丢弃",
            settings::MAX_SCROLLING_HISTORY
          ),
          text_input("10000")
            .h(px(30.0))
            .value(scrolling_history)
            .on_change(move |text: &str| scrolling_history.set(text.to_owned())),
        ))
        .child(stacked(
          "文本编辑器",
          view()
            .flex_col()
            .gap_2()
            .child(settings_select(
              registry_items(editors.iter().map(|kind| kind.label().to_owned())),
              editor_choice,
              open_select,
              SettingsSelect::Editor,
              state.clone(),
              "系统默认",
              false,
              false,
            ))
            .child(when(
              move || {
                settings::RegistryChoice::from_index(editor_choice.get(), editors.len())
                  == settings::RegistryChoice::Custom
              },
              move || {
                stacked_hint(
                  "自定义编辑器路径",
                  "「自定义…」项填的可执行文件\n填绝对路径",
                  text_input("自定义编辑器绝对路径")
                    .h(px(30.0))
                    .value(editor_custom)
                    .on_change(move |text: &str| editor_custom.set(text.to_owned())),
                )
              },
            )),
        ))
        .child(when(cfg!(target_os = "macos"), move || {
          check_row_hint(
            "⌥ 作为 Alt",
            option_as_alt,
            "让 ⌥ 键作为 Alt 修饰键送给终端\n功能开：⌥ 是 Alt，shell 的 meta 快捷键可用\n功能关闭：⌥+字母输入特殊字符，如 ⌥B = ∫",
          )
        }))
        .into_element(),
      SettingsSection::NewSession => view()
        .flex_col()
        .gap_3()
        .child(page_title(
          "新会话",
          "新开会话用的 Shell 与起始目录\n已开会话保持不变",
        ))
        .child(stacked(
          "默认 Shell",
          view()
            .flex_col()
            .gap_2()
            .child(settings_select(
              registry_items(shell_paths.iter().cloned()),
              shell_choice,
              open_select,
              SettingsSelect::Shell,
              state.clone(),
              "系统默认",
              false,
              false,
            ))
            .child(when(
              move || {
                settings::RegistryChoice::from_index(shell_choice.get(), shell_paths.len())
                  == settings::RegistryChoice::Custom
              },
              move || {
                stacked_hint(
                  "自定义 Shell 路径",
                  "「自定义…」项填的可执行文件\n填绝对路径，以登录 Shell 启动",
                  text_input("自定义 Shell 绝对路径")
                    .h(px(30.0))
                    .value(shell_custom)
                    .on_change(move |text: &str| shell_custom.set(text.to_owned())),
                )
              },
            )),
        ))
        .child(stacked_hint(
          "默认工作目录",
          "新会话启动时落在哪个目录\n留空 = home；新会话优先沿用当前会话的目录",
          text_input("留空 = 家目录")
            .h(px(30.0))
            .value(local_workdir)
            .on_change(move |text: &str| local_workdir.set(text.to_owned())),
        ))
        .child(when(cfg!(windows), move || {
          check_row_hint(
            "PowerShell 工作目录同步",
            powershell_cwd,
            "让 PowerShell 在 cd 后上报新目录，重启能恢复到那里\n功能开：新开的 PowerShell 会话上报目录，重启可恢复\n功能关闭：沿用启动时的目录，cd 后退出仍回到启动目录",
          )
        }))
        .into_element(),
      SettingsSection::Sessions => {
        let scrollback_control = match scrollback_dir {
          Some(dir) => {
            let shown = dir.display().to_string();
            view()
              .role(AccessibilityRole::Link)
              .label("打开回滚记录目录")
              .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_row_hover)))
              .rounded(px(4.0))
              .p(px(4.0))
              .on_press(move || {
                let dir = dir.clone();
                spawn(async move {
                  if let Err(error) = std::fs::create_dir_all(&dir) {
                    log::warn!(target: "zhimaterm_app", "settings.scrollback_dir_failed error={error}");
                    return;
                  }
                  if let Err(error) = nsh_core::element::open_path(dir).await {
                    log::warn!(target: "zhimaterm_app", "settings.open_scrollback_dir_failed error={error}");
                  }
                });
              })
              .child(
                text(shown)
                  .text_size(ui_text(11.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().accent)),
              )
              .into_element()
          }
          None => text("配置目录不可用，回滚记录没有落点")
            .text_size(ui_text(11.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text))
            .into_element(),
        };
        view()
          .flex_col()
          .gap_3()
          .child(page_title(
            "会话记录",
            "会话内容的恢复与回滚记录目录\n关掉即停止记录并清空目录",
          ))
          .child(check_row_hint(
            "关闭后恢复会话内容",
            restore_scrollback,
            "重开应用时，本地会话接着上次的终端内容显示\n功能开：续接上次回滚，带「上次会话结束于」分界行\n功能关闭：立即停止记录并清空目录，新会话也不恢复",
          ))
          .child(stacked_hint(
            "回滚记录目录",
            "会话内容保存在哪里；点击路径用系统文件管理器打开\n保留行数跟随「终端」页的滚动历史行数",
            scrollback_control,
          ))
          .into_element()
      }
      SettingsSection::Hooks => view()
        .flex_col()
        .gap_3()
        .child(page_title(
          "Agent hooks",
          "在 Agent 工具里安装 hook，重启后提示恢复 Agent 会话\n安装与卸载立即生效；开关需「应用」\nhook 恢复用的是不带启动参数的基础命令，自定义启动参数可能不保留",
        ))
        .child(check_row_hint(
          "重启后提示恢复 Agent 会话",
          restore_agent,
          "记录 Agent 会话，重启后在网格下方提示恢复\n功能开：记录会话 id 与恢复命令并提示；不会自动执行\n功能关闭：停止记录并清空目录",
        ))
        .child(note(
          "只记录 Agent 自己的 resume 命令，不保存对话内容；检测到安装只作提示，安装/卸载均由这里显式执行。",
        ))
        .child(
          view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(field_label("工具"))
            .child(info_hint(
              "「工具」的说明",
              "只添加本应用的条目，不改你已有的 hook\nSSH 与 WSL 会话不安装\n「未检测到」表示本机没找到该工具的配置目录或命令，仍可显式安装",
            ))
            .child(chip_button("安装/修复全部", move || {
              let outcomes = agent_hook_install::install_detected();
              let failed = outcomes.iter().filter(|outcome| outcome.is_failed()).count();
              hook_message.set(Some(if failed == 0 {
                format!("已安装 {} 个 Agent hooks", outcomes.len())
              } else {
                format!("安装失败：{failed} 个")
              }));
              hook_statuses.set(agent_hook_install::status_all());
              hook_detected.set(agent_hook_install::detected_tools());
            }))
            .child(chip_button("卸载全部", move || {
              let outcomes = agent_hook_install::uninstall_all();
              hook_message.set(Some(format!("已卸载 {} 个 Agent hooks", outcomes.len())));
              hook_statuses.set(agent_hook_install::status_all());
              hook_detected.set(agent_hook_install::detected_tools());
            }))
            .child(chip_button("刷新", move || {
              hook_statuses.set(agent_hook_install::status_all());
              hook_detected.set(agent_hook_install::detected_tools());
              hook_message.set(None);
            }))
            .child(dynamic(move || match hook_message.get() {
              Some(message) => text(message.clone())
                .text_size(ui_text(10.0))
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
    }
  });

  // 当前表单 → 可应用的设置值。校验失败返回文案；「应用」按钮的脏标记与
  // 实际应用共用这一处，避免两套出口口径。
  let edited_values: Rc<dyn Fn() -> Result<SettingsValues, String>> = {
    let terminal_fonts = terminal_fonts.clone();
    let ui_fonts = ui_fonts.clone();
    let shell_paths = shell_paths.clone();
    let editors = editors.clone();
    Rc::new(move || {
      use settings::RegistryChoice;

      let size = settings::validate_font_size(&font_size.get())?;
      let ui_size = settings::validate_ui_font_size(&ui_font_size.get())?;
      let history = settings::validate_scrolling_history(&scrolling_history.get())?;
      let workdir = settings::validate_local_workdir(&local_workdir.get())?;
      let _ = settings::validate_font_features(&features_text.get())?;
      let family = terminal_fonts
        .get(terminal_font.get())
        .cloned()
        .ok_or_else(|| "没有可选的等宽字体".to_owned())?;
      let ui_family = ui_font
        .get()
        .checked_sub(1)
        .and_then(|index| ui_fonts.get(index))
        .cloned();
      let shell = match RegistryChoice::from_index(shell_choice.get(), shell_paths.len()) {
        RegistryChoice::Default => None,
        RegistryChoice::Candidate(index) => {
          let path = shell_paths
            .get(index)
            .ok_or_else(|| "Shell 候选已失效，请重新打开设置".to_owned())?;
          settings::validate_local_shell(path)?
        }
        RegistryChoice::Custom => settings::validate_local_shell(&shell_custom.get())?,
      };
      let editor = match RegistryChoice::from_index(editor_choice.get(), editors.len()) {
        RegistryChoice::Default => None,
        RegistryChoice::Candidate(index) => {
          let kind = editors
            .get(index)
            .ok_or_else(|| "编辑器候选已失效，请重新打开设置".to_owned())?;
          settings::validate_text_editor(kind.id())?
        }
        RegistryChoice::Custom => settings::validate_text_editor(&editor_custom.get())?,
      };
      Ok(SettingsValues {
        font_family: family,
        font_size: size,
        font_ligatures: ligature_on.get(),
        font_features: features_text.get(),
        ui_font_family: ui_family,
        ui_font_size: ui_size,
        scrolling_history: history,
        local_shell: shell,
        local_workdir: workdir,
        option_as_alt: option_as_alt.get(),
        terminal_backend: terminal_backend.get(),
        text_editor: editor,
        restore_scrollback: restore_scrollback.get(),
        restore_agent_sessions: restore_agent.get(),
        powershell_cwd_integration: powershell_cwd.get(),
      })
    })
  };
  // 「应用」只在表单与最近一次应用（或打开时）的值不同时高亮；打开时表单
  // 无效（例如 Shell 已卸载）按有改动处理。应用成功后基线推进到刚应用的
  // 这一份，按钮随之失去高亮。
  let baseline = signal(edited_values().ok());
  let apply_form: Rc<dyn Fn()> = {
    let edited_values = edited_values.clone();
    Rc::new(move || {
      let result = edited_values().and_then(|edited| {
        apply_state.apply_settings(&edited)?;
        baseline.set(Some(edited));
        Ok(())
      });
      match result {
        Ok(()) => error.set(None),
        Err(message) => error.set(Some(message)),
      }
    })
  };
  let enter_state = state.clone();
  let enter_apply = apply_form.clone();
  on_key_with(
    "enter",
    nsh_core::element::KeyOptions {
      when: nsh_core::keymap::When::Always,
      ..Default::default()
    },
    move |_| {
      // 下拉展开时 Enter 归下拉选项，不能顺带提交表单。
      if !enter_state.settings_dropdown_open.get() {
        enter_apply();
      }
    },
  );
  let defaults = crate::settings::Settings::default();
  let reset_defaults = defaults.clone();
  let reset_error = error;
  let reset = move || {
    match section.get() {
      SettingsSection::Fonts => {
        terminal_font.set(0);
        font_size.set(reset_defaults.font_size_or_default().to_string());
        ui_font.set(0);
        ui_font_size.set(reset_defaults.ui_font_size_or_default().to_string());
        ligature_on.set(true);
        features_text.set(String::new());
      }
      SettingsSection::Terminal => {
        terminal_backend.set(reset_defaults.terminal_backend_or_default());
        option_as_alt.set(false);
        scrolling_history.set(reset_defaults.scrolling_history_or_default().to_string());
        editor_choice.set(0);
        editor_custom.set(String::new());
      }
      SettingsSection::NewSession => {
        shell_choice.set(0);
        shell_custom.set(String::new());
        local_workdir.set(String::new());
        powershell_cwd.set(reset_defaults.powershell_cwd_integration_or_default());
      }
      SettingsSection::Sessions => restore_scrollback.set(false),
      SettingsSection::Hooks => restore_agent.set(true),
    }
    reset_error.set(None);
  };

  let apply_button = dynamic({
    let edited_values = edited_values.clone();
    let apply_form = apply_form.clone();
    move || {
      let dirty = match (edited_values(), baseline.get()) {
        (Ok(values), Some(applied)) => values != applied,
        _ => true,
      };
      if dirty {
        let apply = apply_form.clone();
        primary_button("应用 ↵", move || apply()).into_element()
      } else {
        let apply = apply_form.clone();
        secondary_button("应用 ↵", move || apply()).into_element()
      }
    }
  });

  let actions = view()
    .flex_row()
    .items_center()
    .gap_2()
    .child(apply_button)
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
              .text_size(ui_text(13.0))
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
            scroll().flex_1().min_h(px(0.0)).child(
              view()
                .p_5()
                .flex_col()
                .gap_3()
                .child(page)
                .child(view().flex_row().justify_end().child(reset_section))
                .child(dynamic(move || match error.get() {
                  Some(message) => error_text(message).into_element(),
                  None => view().into_element(),
                })),
            ),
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
            Some(message) => error_text(message).into_element(),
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

fn page_title(label: &'static str, hint: &'static str) -> AnyElement {
  view()
    .flex_row()
    .items_center()
    .gap_2()
    .child(
      text(label)
        .text_size(ui_text(14.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
    )
    .child(info_hint(format!("「{label}」的说明"), hint))
    .into_element()
}

/// 终端核心二选一：品牌图按原色保留渐变，名称跟随选中态强调。
fn backend_picker(selected: Signal<BackendKind>) -> AnyElement {
  view()
    .flex_row()
    .gap_2()
    .children(BackendKind::available().iter().copied().map(|backend| {
      let is_selected = move || selected.get() == backend;
      let markup = match backend {
        BackendKind::Alacritty => icons::ALACRITTY,
        BackendKind::Ghostty => icons::GHOSTTY,
      };
      view()
        .flex_1()
        .h(px(44.0))
        .flex_row()
        .items_center()
        .justify_center()
        .gap_2()
        .rounded(px(6.0))
        .border_1()
        .border_color(move || {
          color(if is_selected() {
            zhimaterm_ui::theme::tokens().accent
          } else {
            zhimaterm_ui::theme::tokens().border_control
          })
        })
        .bg(move || {
          color(if is_selected() {
            zhimaterm_ui::theme::tokens().bg_input
          } else {
            zhimaterm_ui::theme::tokens().bg_panel
          })
        })
        .role(AccessibilityRole::Button)
        .label(backend.display_name())
        .accessibility_state(move || AccessibilityState {
          selected: is_selected(),
          ..AccessibilityState::default()
        })
        .on_press(move || selected.set(backend))
        .child(
          svg(ImageSrc::svg_markup(markup))
            .size(px(20.0))
            .pointer_events(PointerEvents::None),
        )
        .child(
          text(backend.display_name())
            .text_size(ui_text(11.0))
            .text_color(move || {
              color(if is_selected() {
                zhimaterm_ui::theme::tokens().fg
              } else {
                zhimaterm_ui::theme::tokens().fg_secondary
              })
            }),
        )
        .into_element()
    }))
    .into_element()
}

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
    view()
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
          ))
          .into_element()
      }))
      .into_element()
  };
  view()
    .w_full()
    .flex_1()
    .min_h(px(0.0))
    .child(scroll().test_id("connect-list").h_full().child(body))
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
    .child(scroll().h_full().child(form))
    .into_element()
}

#[component]
fn ConnectModal() -> impl IntoElement {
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
    .min_w(px(520.0))
    .max_w(px(720.0))
    .h(height),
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
      // 吃满模态内容区（modal_card 内容区是 flex_1 min_h(0)）：窗口较矮时
      // 固定 max_h 会被 overflow_hidden 裁掉且滚不到。
      scroll_area(content),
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
        .text_size(ui_text(11.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
    )
    .child(key_badge(keys))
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
                .text_size(ui_text(11.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
            )
            .child(
              text(if detected { "已检测" } else { "未检测到" })
                .text_size(ui_text(9.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            ),
        )
        .child(
          text(state_text)
            .text_size(ui_text(9.0))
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
            .text_size(ui_text(8.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_dim)),
        ),
    )
    .child(chip_button(if installed { "卸载" } else { "安装" }, move || {
      let outcome = if installed {
        agent_hook_install::uninstall_one(tool)
      } else {
        agent_hook_install::install_one(tool)
      };
      action_message.set(Some(outcome.message()));
      action_state.set(agent_hook_install::status_all());
      action_detected.set(agent_hook_install::detected_tools());
    }))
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
      floating_card()
        .test_id("theme-panel")
        .absolute()
        .top(px(38.0))
        .right(px(12.0))
        .w(px(250.0))
        .h(px(520.0))
        .flex_col()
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
                        .text_size(ui_text(11.0))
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
    // 有未读才置已读并推版本：侧栏 SFTP 段的小圆点据此熄灭（ADR-067 §2）。
    // 无条件推版本会让这段渲染自身触发重渲染。
    if history.has_fresh() {
      history.mark_seen();
      entry.history_rev.update(|rev| *rev += 1);
    }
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
        .flex_col()
        .child(empty_state_panel(
          "还没有操作记录",
          "下载、删除与转发操作完成后会留在这里",
        ))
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
          .child(text(mark).text_size(ui_text(10.0)).text_color(move || color(tint)))
          .child(
            text(text_value)
              .flex_1()
              .min_w(px(0.0))
              .truncate()
              .text_size(ui_text(10.0))
              .text_color(move || color(tint)),
          )
          .child(
            text(time)
              .flex_none()
              .text_size(ui_text(10.0))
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
      scroll_area(content),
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

/// WSL 管理弹窗（ADR-056；nsh 形态见 ADR-073 修订）：分发版列表（连接/设默认/
/// 终止/设置/删除）+ 新增安装子层 + 分发版设置子层。nsh 无 GPUI 浮层栈，
/// 子层用同一张卡片换页（视图信号在外壳，见 [`crate::state::WslView`]），
/// 确认与结果提示并入底部动作区左侧（状态互斥，空闲不占位）。全部阻塞
/// wsl.exe 调用走 `blocking`，不在 UI 线程执行；命令层本体在 `zhimaterm_local::wsl`。
#[cfg(windows)]
#[component]
fn WslManagerModal() -> impl IntoElement {
  use zhimaterm_local::wsl::{self, WslConfSettings};

  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let distros = signal(Vec::<wsl::WslDistro>::new());
  let version = signal(None::<(String, Option<String>)>);
  let busy = signal(None::<String>);
  let message = signal(None::<(String, bool)>);
  let pending_confirm = signal(None::<WslConfirm>);
  let back_list = state.wsl_view;

  // 在线安装候选与表单（打开子层时才拉候选，GPUI 基线口径）
  let online = signal(WslOnline::NotLoaded);
  let install_selected = signal(None::<usize>);
  let mirror_open = signal(false);
  let install_notice = signal(None::<String>);
  let install_location = signal(String::new());
  let install_name = signal(String::new());
  let install_user = signal(String::new());
  let install_vhd_size = signal(String::new());
  let install_no_launch = signal(true);
  let install_web_download = signal(false);
  let install_fixed_vhd = signal(false);

  // 分发版设置子层会话
  let settings_state = signal(None::<WslSettingsState>);
  let settings_notice = signal(None::<String>);

  // 后台任务统一挂组件作用域：nsh 的 spawn 「随创建时的 owner 存亡」，
  // 在按压处理器里直接 spawn 会落到所在视图子树的作用域——切子视图
  // （列表↔设置/新增）立刻销毁那棵子树，连同正在跑的 wsl.exe 调用一起
  // 取消，状态就永远停在「正在读取」（nsh-base 组件同款 owner.run 模式）。
  let task_owner = Owner::current();

  let first = stored(false);
  effect(move || {
    if first.with(|loaded| *loaded) {
      return;
    }
    first.with(|loaded| *loaded = true);
    busy.set(Some("正在读取 WSL 分发版…".to_owned()));
    task_owner.run(|| {
      spawn(async move {
        distros.set(nsh_core::element::blocking(wsl::list_distros).await.unwrap_or_default());
        version.set(
          nsh_core::element::blocking(wsl::version)
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|text| wsl_version_summary(&text)),
        );
        busy.set(None);
      })
    });
  });

  // 命令执行单点：进忙碌态（期间全部入口禁用），完成即重查注册表刷新列表，
  // 并收掉分发版设置子层（GPUI 基线：execute 完成清编辑态）。成功提示只给
  // 界面看不出变化的操作（稀疏/移动/调大小/更新/保存设置），失败一律红字横幅。
  let execute: WslExecute = {
    let state = state.clone();
    Rc::new(move |label, success_message, job| {
      if busy.get_untracked().is_some() {
        return;
      }
      busy.set(Some(format!("正在{label}")));
      message.set(None);
      let state = state.clone();
      task_owner.run(|| {
        spawn(async move {
          match nsh_core::element::blocking(job).await {
            Ok(Ok(())) => {
              if let Some(text) = success_message {
                message.set(Some((text, false)));
              }
            }
            Ok(Err(error)) => message.set(Some((error, true))),
            Err(error) => message.set(Some((format!("WSL 操作失败：{error}"), true))),
          }
          distros.set(nsh_core::element::blocking(wsl::list_distros).await.unwrap_or_default());
          settings_state.set(None);
          if state.wsl_view.get_untracked() == WslView::DistroSettings {
            state.wsl_view.set(WslView::List);
          }
          busy.set(None);
        })
      });
    })
  };

  let refresh: Rc<dyn Fn()> = {
    Rc::new(move || {
      if busy.get_untracked().is_some() {
        return;
      }
      busy.set(Some("正在刷新列表".to_owned()));
      message.set(None);
      task_owner.run(|| {
        spawn(async move {
          distros.set(nsh_core::element::blocking(wsl::list_distros).await.unwrap_or_default());
          busy.set(None);
        })
      });
    })
  };

  let load_online: Rc<dyn Fn()> = {
    Rc::new(move || {
      if busy.get_untracked().is_some() {
        return;
      }
      online.set(WslOnline::Loading);
      task_owner.run(|| {
        spawn(async move {
          online.set(match nsh_core::element::blocking(wsl::list_online).await {
            Ok(Ok(names)) if !names.is_empty() => WslOnline::Ready(names),
            Ok(Ok(_)) => WslOnline::Failed("没有查到可安装的 Distribution".to_owned()),
            Ok(Err(error)) => WslOnline::Failed(error),
            Err(error) => WslOnline::Failed(format!("WSL 操作失败：{error}")),
          });
        })
      });
    })
  };

  // 后台读取 /etc/wsl.conf（会启动分发版）；期间换目标/离开则丢弃迟到结果
  let load_conf: Rc<dyn Fn(String)> = {
    Rc::new(move |distro| {
      let target = distro.clone();
      task_owner.run(|| {
        spawn(async move {
          let text = nsh_core::element::blocking(move || wsl::read_wsl_conf(&target)).await;
          let still_loading = matches!(
            settings_state.get_untracked(),
            Some(WslSettingsState::Loading(current)) if current == distro
          );
          if !still_loading {
            return;
          }
          settings_state.set(Some(match text {
            Ok(Ok(original)) => WslSettingsState::Ready(Rc::new(WslConfDraft::new(distro, original))),
            Ok(Err(error)) => WslSettingsState::Failed(distro, error),
            Err(error) => WslSettingsState::Failed(distro, format!("WSL 操作失败：{error}")),
          }));
        })
      });
    })
  };

  let open_settings: Rc<dyn Fn(String, bool)> = {
    let state = state.clone();
    let load_conf = load_conf.clone();
    Rc::new(move |distro, running| {
      if busy.get_untracked().is_some() {
        return;
      }
      settings_notice.set(None);
      settings_state.set(Some(if running {
        WslSettingsState::Loading(distro.clone())
      } else {
        WslSettingsState::NotRunning(distro.clone())
      }));
      state.wsl_view.set(WslView::DistroSettings);
      if running {
        load_conf(distro);
      }
    })
  };

  let start_read: Rc<dyn Fn()> = {
    let load_conf = load_conf.clone();
    Rc::new(move || {
      let Some(WslSettingsState::NotRunning(distro)) = settings_state.get_untracked() else {
        return;
      };
      settings_state.set(Some(WslSettingsState::Loading(distro.clone())));
      load_conf(distro);
    })
  };

  // 离开子层回列表：清下拉/设置会话（迟到的 conf 读取因此被丢弃）
  let back: Rc<dyn Fn()> = {
    let state = state.clone();
    Rc::new(move || {
      mirror_open.set(false);
      state.wsl_dropdown_open.set(false);
      settings_state.set(None);
      state.wsl_view.set(WslView::List);
    })
  };

  let confirm_pending: Rc<dyn Fn()> = {
    let execute = execute.clone();
    Rc::new(move || {
      let Some(confirm) = pending_confirm.get_untracked() else {
        return;
      };
      pending_confirm.set(None);
      match confirm {
        WslConfirm::Delete(name) => {
          let label = format!("删除 {name}");
          execute(label, None, Box::new(move || wsl::unregister(&name).map(|_| ())));
        }
        WslConfirm::ForceShutdown => {
          execute(
            "强制关闭全部 Distribution".to_owned(),
            None,
            Box::new(|| wsl::shutdown(true).map(|_| ())),
          );
        }
        WslConfirm::Move { name, location } => {
          let label = format!("移动 {name}");
          let message_text = format!("{label}完成");
          execute(
            label,
            Some(message_text),
            Box::new(move || wsl::manage_move(&name, &location).map(|_| ())),
          );
        }
      }
    })
  };

  let submit_install: Rc<dyn Fn()> = {
    let execute = execute.clone();
    let state = state.clone();
    Rc::new(move || {
      if busy.get_untracked().is_some() {
        return;
      }
      let optional = |value: Signal<String>| {
        let text = value.get_untracked().trim().to_owned();
        (!text.is_empty()).then_some(text)
      };
      let user = optional(install_user);
      if let Some(user_name) = &user
        && !wsl::is_valid_user_name(user_name)
      {
        install_notice.set(Some(
          "自定义用户名不合法：字母或 _ 开头，只能含字母、数字、_ . -".to_owned(),
        ));
        return;
      }
      let WslOnline::Ready(names) = online.get_untracked() else {
        install_notice.set(Some("镜像列表已过期，请重新选择".to_owned()));
        return;
      };
      let Some(selected) = install_selected.get_untracked() else {
        install_notice.set(Some("先在下拉里选择要安装的 Distribution".to_owned()));
        return;
      };
      let Some(distro) = names.get(selected).cloned() else {
        install_notice.set(Some("镜像列表已过期，请重新选择".to_owned()));
        install_selected.set(None);
        return;
      };
      install_notice.set(None);
      let location = optional(install_location);
      let name = optional(install_name);
      let vhd_size = optional(install_vhd_size);
      let no_launch = install_no_launch.get_untracked();
      let web_download = install_web_download.get_untracked();
      let fixed_vhd = install_fixed_vhd.get_untracked();
      mirror_open.set(false);
      state.wsl_dropdown_open.set(false);
      state.wsl_view.set(WslView::List);
      let label = format!("安装 {distro}");
      let job_name = name.clone();
      execute(
        label,
        None,
        Box::new(move || {
          // 带 --name 时注册名与分发名不同：装后落地与终止都对注册名操作
          let registered = job_name.clone().unwrap_or_else(|| distro.clone());
          wsl::install(
            &distro,
            location.as_deref(),
            name.as_deref(),
            no_launch,
            web_download,
            fixed_vhd,
            vhd_size.as_deref(),
          )
          .map(|_| ())?;
          // 自定义用户名装完以 root 创建并设默认（会短暂启动一次分发版）；
          // 「装完不自动启动」时随后终止恢复稳态（GPUI 基线顺序）
          if let Some(user_name) = &user {
            wsl::install_set_default_user(&registered, user_name)?;
          }
          if no_launch {
            wsl::terminate(&registered)
              .map(|_| ())
              .map_err(|message| format!("设置用户后终止 Distribution 失败：{message}"))?;
          }
          Ok(())
        }),
      );
    })
  };

  let save_settings: Rc<dyn Fn()> = {
    let execute = execute.clone();
    let state = state.clone();
    Rc::new(move || {
      if busy.get_untracked().is_some() {
        return;
      }
      let Some(WslSettingsState::Ready(draft)) = settings_state.get_untracked() else {
        return;
      };
      let current = draft.conf.get_untracked();
      let optional = |value: Signal<String>| {
        let text = value.get_untracked().trim().to_owned();
        (!text.is_empty()).then_some(text)
      };
      // 布尔键一律写显式值（当前显示值）；文本留空 = 删键恢复默认
      let conf = WslConfSettings {
        boot_systemd: Some(WslConfBool::BootSystemd.display(&current)),
        boot_command: optional(draft.boot_command),
        boot_protect_binfmt: Some(WslConfBool::BootProtectBinfmt.display(&current)),
        boot_init_timeout: optional(draft.boot_init_timeout),
        network_generate_hosts: Some(WslConfBool::NetworkGenerateHosts.display(&current)),
        network_generate_resolv_conf: Some(WslConfBool::NetworkGenerateResolvConf.display(&current)),
        network_hostname: optional(draft.hostname),
        interop_enabled: Some(WslConfBool::InteropEnabled.display(&current)),
        interop_append_windows_path: Some(WslConfBool::InteropAppendWindowsPath.display(&current)),
        gpu_enabled: Some(WslConfBool::GpuEnabled.display(&current)),
        gpu_append_lib_path: Some(WslConfBool::GpuAppendLibPath.display(&current)),
        time_use_windows_timezone: Some(WslConfBool::TimeUseWindowsTimezone.display(&current)),
        automount_enabled: Some(WslConfBool::AutomountEnabled.display(&current)),
        automount_mount_fs_tab: Some(WslConfBool::AutomountMountFsTab.display(&current)),
        automount_root: optional(draft.automount_root),
        automount_options: optional(draft.automount_options),
        automount_ldconfig: Some(WslConfBool::AutomountLdconfig.display(&current)),
        automount_cgroups: optional(draft.automount_cgroups),
        user_default: optional(draft.user),
      };
      let merged = wsl::merge_wsl_conf(&draft.original, &conf);
      let distro = draft.distro.clone();
      settings_state.set(None);
      state.wsl_view.set(WslView::List);
      execute(
        "保存设置".to_owned(),
        Some(format!(
          "已保存 {distro} 的设置；需要终止并重新打开该 Distribution 后生效"
        )),
        Box::new(move || wsl::write_wsl_conf(&distro, &merged)),
      );
    })
  };

  let render_list = {
    let state = state.clone();
    let execute = execute.clone();
    let refresh = refresh.clone();
    let confirm_pending = confirm_pending.clone();
    let open_install: Rc<dyn Fn()> = {
      let load_online = load_online.clone();
      let state = state.clone();
      Rc::new(move || {
        if busy.get_untracked().is_some() {
          return;
        }
        install_selected.set(None);
        mirror_open.set(false);
        install_notice.set(None);
        state.wsl_view.set(WslView::Install);
        if matches!(online.get_untracked(), WslOnline::NotLoaded) {
          load_online();
        }
      })
    };
    move || -> AnyElement {
      let state = state.clone();
      let execute = execute.clone();
      let refresh = refresh.clone();
      let open_install = open_install.clone();
      let rows = dynamic({
        let state = state.clone();
        let execute = execute.clone();
        let open_settings = open_settings.clone();
        move || {
          let busy_now = busy.get().is_some();
          let list = distros.get();
          if list.is_empty() {
            return view()
              .flex_col()
              .gap_1()
              .child(
                text(if busy_now {
                  "正在读取…"
                } else {
                  "本机还没有已安装的 Distribution——点下方「新增 WSL」从官方候选安装。"
                })
                .text_size(ui_text(11.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
              )
              .into_element();
          }
          view()
            .flex_col()
            .gap_2()
            .children(list.into_iter().map(|distro| {
              let name = distro.name.clone();
              let connect_state = state.clone();
              let connect_name = name.clone();
              let execute_default = execute.clone();
              let execute_terminate = execute.clone();
              let open_settings_row = open_settings.clone();
              let default_name = name.clone();
              let terminate_name = name.clone();
              let settings_name = name.clone();
              let delete_name = name.clone();
              let running = distro.running;
              // 副行：家族（首字母大写）+ 系统版本 + WSL 大版本 + 磁盘占用 + 安装路径
              let mut parts: Vec<String> = Vec::new();
              if let Some(flavor) = &distro.flavor {
                let mut chars = flavor.chars();
                parts.push(
                  chars
                    .next()
                    .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                    .unwrap_or_else(|| flavor.clone()),
                );
              }
              if let Some(os_version) = &distro.os_version {
                parts.push(os_version.clone());
              }
              if let Some(wsl_version) = distro.wsl_version {
                parts.push(format!("WSL{wsl_version}"));
              }
              if let Some(size) = distro.size_bytes {
                parts.push(human_bytes(size));
              }
              if let Some(base_path) = &distro.base_path {
                parts.push(base_path.clone());
              }
              let mut actions = view().flex_none().flex_row().items_center().gap(px(4.0));
              if !distro.is_default {
                actions = actions.child(wsl_row_button("默认", false, !busy_now, move || {
                  let label = format!("设置 {default_name} 为默认");
                  let name = default_name.clone();
                  execute_default(label, None, Box::new(move || wsl::set_default(&name).map(|_| ())));
                }));
              }
              if running {
                actions = actions.child(wsl_row_button("终止", false, !busy_now, move || {
                  let label = format!("终止 {terminate_name}");
                  let name = terminate_name.clone();
                  execute_terminate(label, None, Box::new(move || wsl::terminate(&name).map(|_| ())));
                }));
              }
              actions = actions.child(wsl_row_button("设置", false, !busy_now, move || {
                open_settings_row(settings_name.clone(), running);
              }));
              actions = actions.child(wsl_row_button("删除", true, !busy_now, move || {
                if !busy_now {
                  pending_confirm.set(Some(WslConfirm::Delete(delete_name.clone())));
                }
              }));
              view()
                .flex_col()
                .p_2()
                .rounded(px(5.0))
                .border_1()
                .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
                .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
                .child(
                  view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                      // 行主体点击开会话并收掉管理弹窗；行尾按钮在主体之外
                      view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_col()
                        .gap(px(2.0))
                        .role(nsh_core::AccessibilityRole::Button)
                        .label({
                          let label_name = connect_name.clone();
                          move || format!("打开 {label_name}")
                        })
                        .on_press(move || {
                          connect_state.open_wsl(connect_name.clone());
                          connect_state.modal.set(Modal::None);
                        })
                        .child(
                          view()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                              text(name)
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(ui_text(12.0))
                                .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
                            )
                            .children(distro.is_default.then(wsl_default_tag))
                            .child(wsl_status_chip(running)),
                        )
                        .children((!parts.is_empty()).then(|| {
                          // 副行可能拼进很长的安装路径，截断保行高稳定。
                          text(parts.join(" · "))
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(ui_text(10.0))
                            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                            .into_element()
                        })),
                    )
                    .child(actions),
                )
                .into_element()
            }))
            .into_element()
        }
      });
      // 底部动作区兼状态区：左侧互斥显示待确认文案/忙碌/结果，右侧动作
      // 按钮；有待确认时按钮组让位给「取消/确认」。空闲时左侧是空弹簧，
      // 不再有常驻空槽把列表往下顶出一条空白。
      let footer = dynamic({
        let state = state.clone();
        let execute = execute.clone();
        let refresh = refresh.clone();
        let open_install = open_install.clone();
        let confirm_pending = confirm_pending.clone();
        move || {
          let confirm = pending_confirm.get();
          let busy_label = busy.get();
          let message_now = message.get();
          let close_state = state.clone();
          let status = confirm
            .as_ref()
            .map(|item| {
              let (body, _, danger) = wsl_confirm_copy(item);
              (
                body,
                if danger {
                  WslStatusTone::Danger
                } else {
                  WslStatusTone::Notice
                },
              )
            })
            .or_else(|| busy_label.clone().map(|label| (label, WslStatusTone::Busy)))
            .or_else(|| {
              message_now.clone().map(|(value, danger)| {
                (
                  value,
                  if danger {
                    WslStatusTone::Danger
                  } else {
                    WslStatusTone::Notice
                  },
                )
              })
            });
          let actions = if confirm.is_some() {
            wsl_confirm_actions(pending_confirm, confirm_pending.clone())
          } else {
            let enabled = busy_label.is_none();
            let execute_shutdown = execute.clone();
            let execute_update = execute.clone();
            let refresh_now = refresh.clone();
            let open_install_now = open_install.clone();
            view()
              .flex_row()
              .items_center()
              .gap_2()
              .child(wsl_action_button(
                "新增 WSL",
                WslButtonKind::Primary,
                enabled,
                move || open_install_now(),
              ))
              .child(wsl_vdivider())
              .child(wsl_action_button(
                "全部关闭",
                WslButtonKind::Secondary,
                enabled,
                move || {
                  execute_shutdown(
                    "关闭全部 Distribution".to_owned(),
                    None,
                    Box::new(|| wsl::shutdown(false).map(|_| ())),
                  )
                },
              ))
              .child(wsl_action_button(
                "更新 WSL",
                WslButtonKind::Secondary,
                enabled,
                move || {
                  let label = "更新 WSL".to_owned();
                  let message_text = format!("{label}完成");
                  execute_update(label, Some(message_text), Box::new(|| wsl::update().map(|_| ())))
                },
              ))
              .child(wsl_action_button(
                "刷新列表",
                WslButtonKind::Secondary,
                enabled,
                move || refresh_now(),
              ))
              .child(wsl_vdivider())
              .child(wsl_action_button(
                "强制关闭",
                WslButtonKind::Danger,
                enabled,
                move || {
                  if enabled {
                    pending_confirm.set(Some(WslConfirm::ForceShutdown));
                  }
                },
              ))
              .child(wsl_action_button("关闭", WslButtonKind::Secondary, true, move || {
                close_state.modal.set(Modal::None)
              }))
              .into_element()
          };
          view()
            .w_full()
            .flex_row()
            .items_center()
            .gap_2()
            .child(wsl_footer_status(status))
            .child(actions)
            .into_element()
        }
      });
      modal_card_sized(
        px(620.0).into(),
        "WSL 管理",
        // 版本两行在顶部（ADR-073 修订）：WSL 版本 + 内核版本各占一行，不再
        // 拼进标题；列表内容高度出现、超过 300 限高滚动（ADR-073），
        // flex_1 + min_h(0) 让窗口较矮时随卡片收缩，不被 overflow_hidden 裁死。
        view()
          .flex_col()
          .gap_1()
          .child({
            let version = version;
            dynamic(move || {
              let Some((wsl_version, kernel)) = version.get() else {
                return view().into_element();
              };
              view()
                .flex_col()
                .gap(px(2.0))
                .px_2()
                .child(kv_row("WSL 版本", wsl_version))
                .children(kernel.map(|kernel| kv_row("内核版本", kernel)))
                .into_element()
            })
          })
          .child(scroll().max_h(px(300.0)).flex_1().min_h(px(0.0)).child(rows)),
        footer,
      )
      .into_element()
    }
  };

  let render_install = {
    let state = state.clone();
    let load_online = load_online.clone();
    let submit_install = submit_install.clone();
    let back = back.clone();
    move || -> AnyElement {
      let state = state.clone();
      let load_online = load_online.clone();
      let submit_install = submit_install.clone();
      let back = back.clone();
      let body = dynamic(move || {
        let busy_now = busy.get().is_some();
        let online_now = online.get();
        let (items, ready, trigger_label) = match &online_now {
          WslOnline::Ready(names) => {
            let label = match install_selected.get() {
              Some(index) => names
                .get(index)
                .cloned()
                .unwrap_or_else(|| format!("点击选择 Distribution（共 {} 个）", names.len())),
              None => format!("点击选择 Distribution（共 {} 个）", names.len()),
            };
            (
              names
                .iter()
                .enumerate()
                .map(|(index, name)| SelectItem::new(index.to_string(), name.clone()))
                .collect::<Vec<_>>(),
              true,
              label,
            )
          }
          WslOnline::Failed(_) => (Vec::new(), false, "镜像列表加载失败".to_owned()),
          WslOnline::NotLoaded | WslOnline::Loading => (Vec::new(), false, "正在加载镜像列表".to_owned()),
        };
        let mirror = view()
          .flex_col()
          .gap_1()
          .child(
            select()
              .test_id("wsl-mirror-select")
              .w_full()
              .accessibility_label("Distribution")
              .placeholder("点击选择 Distribution")
              .disabled(!ready)
              .popup_style(select_popup_style)
              .item_class(SELECT_ITEM_CLASS)
              .items(items)
              .value(move || {
                install_selected
                  .get()
                  .map(|index| SharedString::from(index.to_string()))
              })
              .open(move || Some(mirror_open.get()))
              .on_open_change({
                let state = state.clone();
                move |event: &SelectEvent| {
                  if let SelectEvent::OpenChange(next, _) = event {
                    mirror_open.set(*next);
                    state.wsl_dropdown_open.set(*next);
                  }
                }
              })
              .on_change(move |value: &Option<SharedString>| {
                let Some(value) = value else {
                  return;
                };
                if let Ok(index) = value.parse::<usize>() {
                  install_selected.set(Some(index));
                }
              })
              .trigger(select_trigger(move || trigger_label.clone())),
          )
          .children(match &online_now {
            WslOnline::Failed(error) => Some(
              view()
                .flex_col()
                .gap_1()
                .child(banner(error.clone(), true))
                .child(secondary_button("重试", {
                  let load_online = load_online.clone();
                  move || load_online()
                }))
                .into_element(),
            ),
            _ => None,
          });
        let pick_location: Rc<dyn Fn()> = Rc::new(move || {
          if busy.get_untracked().is_some() {
            return;
          }
          task_owner.run(|| {
            spawn(async move {
              if let Ok(Some(paths)) = pick_paths(OpenDialog::folders().multiple(false)).await
                && let Some(path) = paths.first()
              {
                install_location.set(path.to_string_lossy().into_owned());
              }
            })
          });
        });
        let location_row = view()
          .flex_row()
          .items_end()
          .gap_2()
          .child(
            view().flex_1().min_w(px(0.0)).child(stacked(
              "安装位置（留空 = 系统默认）",
              text_input("默认（用户目录）")
                .value(install_location)
                .on_change(move |text: &str| install_location.set(text.to_owned())),
            )),
          )
          .child(secondary_button("选择", move || pick_location()));
        let option = |label: &'static str, explanation: &'static str, value: Signal<bool>| {
          view()
            .flex_col()
            .child(check_row(label, value))
            .child(
              text(explanation)
                .text_size(ui_text(10.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            )
            .into_element()
        };
        view()
          .flex_col()
          .gap_2()
          .child(mirror)
          .child(location_row)
          .child(stacked(
            "自定义名称（留空 = 与 Distribution 同名）",
            text_input("与 Distribution 同名")
              .value(install_name)
              .on_change(move |text: &str| install_name.set(text.to_owned())),
          ))
          .child(stacked(
            "自定义用户名（留空 = Distribution 默认）",
            text_input("Distribution 默认（首次启动引导创建）")
              .value(install_user)
              .on_change(move |text: &str| install_user.set(text.to_owned())),
          ))
          .child(stacked(
            "磁盘大小（如 256GB，留空 = 默认）",
            text_input("默认大小")
              .value(install_vhd_size)
              .on_change(move |text: &str| install_vhd_size.set(text.to_owned())),
          ))
          .child(option(
            "装完不自动启动",
            "装完不自动启动该 Distribution、不进首次设置向导，回到管理页列表手动打开。",
            install_no_launch,
          ))
          .child(option(
            "从网络下载",
            "从网络源而非 Microsoft Store 下载 Distribution；商店登录或同步有问题时勾选。",
            install_web_download,
          ))
          .child(option(
            "固定大小磁盘",
            "创建时按上方「磁盘大小」上限一次性占满文件（性能更稳、占用即刻确定）；不勾则按需增长。默认上限 1TB。",
            install_fixed_vhd,
          ))
          .child(
            text(if busy_now {
              "有命令在运行，操作已暂停"
            } else {
              "wsl --install -d；确认后开始下载安装，进度与结果在管理页头部状态行。自定义用户名在装完后创建并设为默认（会短暂启动一次该 Distribution），勾选「装完不自动启动」时随后终止。"
            })
            .text_size(ui_text(10.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
          )
          .children(install_notice.get().map(|notice| banner(notice, true).into_element()))
          .into_element()
      });
      let footer = dynamic({
        let submit_install = submit_install.clone();
        let back = back.clone();
        move || {
          let has_mirror = matches!(online.get(), WslOnline::Ready(_)) && install_selected.get().is_some();
          let enabled = !busy.get().is_some() && has_mirror;
          let submit = submit_install.clone();
          let back_now = back.clone();
          view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(wsl_action_button(
              "安装",
              WslButtonKind::Primary,
              enabled,
              move || submit(),
            ))
            .child(view().flex_1())
            .child(wsl_action_button("关闭", WslButtonKind::Secondary, true, move || {
              back_now()
            }))
            .into_element()
        }
      });
      modal_card_sized(
        px(480.0).into(),
        "新增 WSL",
        view()
          .flex_1()
          .min_h(px(0.0))
          .flex_col()
          .child(scroll().flex_1().min_h(px(0.0)).child(body)),
        footer,
      )
      // modal_card_sized 只限 max_h，卡片高度随内容走；内层 scroll().flex_1
      // 在自适应高度的卡片里内蕴高度为 0，表单会整体塌缩，必须像连接弹窗
      // 一样在外层钉住高度（ADR-056）。
      .h(px(560.0))
      .into_element()
    }
  };

  let render_settings = {
    let execute = execute.clone();
    let save_settings = save_settings.clone();
    let start_read = start_read.clone();
    let back = back.clone();
    let confirm_pending = confirm_pending.clone();
    move || -> AnyElement {
      let execute = execute.clone();
      let save_settings = save_settings.clone();
      let start_read = start_read.clone();
      let back = back.clone();
      let body = dynamic(move || {
        let busy_now = busy.get().is_some();
        // 订阅校验提示：随其变化重绘设置正文
        let _ = settings_notice.get();
        let note = view()
          .flex_none()
          .child(
            text("以下为 /etc/wsl.conf 的 Distribution 级配置；修改保存后需终止并重新打开 Distribution 才生效。来源：learn.microsoft.com/windows/wsl/wsl-config")
              .text_size(ui_text(10.0))
              .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
          )
          .into_element();
        let main: AnyElement = match settings_state.get() {
          Some(WslSettingsState::NotRunning(distro)) => view()
            .flex_col()
            .gap_1()
            .child(
              text(format!("{distro} 当前未运行。"))
                .text_size(ui_text(11.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
            )
            .child(
              text("读取 /etc/wsl.conf 需要启动 Distribution（通常需要数秒）。点下方「启动并读取」确认后开始；只想改配置、不想现在启动的话，先关闭这个窗口。")
                .text_size(ui_text(10.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            )
            .into_element(),
          Some(WslSettingsState::Failed(_, message)) => banner(message, true).into_element(),
          Some(WslSettingsState::Ready(draft)) => {
            wsl_conf_ready_body(&draft, busy_now, &execute, settings_notice, pending_confirm)
          }
          _ => text("正在读取 /etc/wsl.conf")
            .text_size(ui_text(11.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
            .into_element(),
        };
        let show_note = !matches!(settings_state.get_untracked(), Some(WslSettingsState::NotRunning(_)));
        view()
          .flex_col()
          .gap_3()
          .children(show_note.then_some(note))
          .child(main)
          .into_element()
      });
      let footer = dynamic({
        let save_settings = save_settings.clone();
        let start_read = start_read.clone();
        let back = back.clone();
        let confirm_pending = confirm_pending.clone();
        move || {
          let confirm = pending_confirm.get();
          let busy_label = busy.get();
          let message_now = message.get();
          let busy_now = busy_label.is_some();
          let not_running = matches!(settings_state.get(), Some(WslSettingsState::NotRunning(_)));
          let ready = matches!(settings_state.get(), Some(WslSettingsState::Ready(_)));
          let (label, enabled) = if not_running {
            ("启动并读取", !busy_now)
          } else {
            ("保存设置", !busy_now && ready)
          };
          let save = save_settings.clone();
          let start = start_read.clone();
          let back_now = back.clone();
          let status = confirm
            .as_ref()
            .map(|item| {
              let (body, _, danger) = wsl_confirm_copy(item);
              (
                body,
                if danger {
                  WslStatusTone::Danger
                } else {
                  WslStatusTone::Notice
                },
              )
            })
            .or_else(|| busy_label.clone().map(|label| (label, WslStatusTone::Busy)))
            .or_else(|| {
              message_now.clone().map(|(value, danger)| {
                (
                  value,
                  if danger {
                    WslStatusTone::Danger
                  } else {
                    WslStatusTone::Notice
                  },
                )
              })
            });
          let actions = if confirm.is_some() {
            wsl_confirm_actions(pending_confirm, confirm_pending.clone())
          } else {
            view()
              .flex_row()
              .items_center()
              .gap_2()
              .child(wsl_action_button(label, WslButtonKind::Primary, enabled, move || {
                if not_running {
                  start()
                } else if ready {
                  save()
                }
              }))
              .child(wsl_action_button("关闭", WslButtonKind::Secondary, true, move || {
                back_now()
              }))
              .into_element()
          };
          view()
            .w_full()
            .flex_row()
            .items_center()
            .gap_2()
            .child(wsl_footer_status(status))
            .child(actions)
            .into_element()
        }
      });
      modal_card_sized(
        px(460.0).into(),
        move || match settings_state.get() {
          Some(WslSettingsState::Ready(draft)) => format!("Distribution 设置 — {}", draft.distro),
          Some(WslSettingsState::NotRunning(distro))
          | Some(WslSettingsState::Loading(distro))
          | Some(WslSettingsState::Failed(distro, _)) => format!("Distribution 设置 — {distro}"),
          None => "Distribution 设置".to_owned(),
        },
        view()
          .flex_1()
          .min_h(px(0.0))
          .flex_col()
          .child(scroll().flex_1().min_h(px(0.0)).child(body)),
        footer,
      )
      // 同「新增 WSL」：外层钉高度，否则内层 flex_1 滚动区塌缩成空卡片。
      .h(px(640.0))
      .into_element()
    }
  };

  let backdrop_state = state.clone();
  let back_for_backdrop = back.clone();
  overlay(
    move || {
      if backdrop_state.wsl_view.get_untracked() != WslView::List {
        back_for_backdrop()
      } else {
        backdrop_state.modal.set(Modal::None)
      }
    },
    dynamic(move || match back_list.get() {
      WslView::List => render_list(),
      WslView::Install => render_install(),
      WslView::DistroSettings => render_settings(),
    }),
  )
}

#[cfg(windows)]
use zhimaterm_local::wsl::WslConfSettings;

/// 管理命令执行口：(动作名, 成功提示文案, 后台作业)；None 文案 = 界面已可见不提示。
#[cfg(windows)]
type WslExecute = Rc<dyn Fn(String, Option<String>, Box<dyn FnOnce() -> Result<(), String> + Send>)>;

/// 在线安装候选的加载态（打开安装子层时才拉；失败在子层内呈现并可重试）。
#[cfg(windows)]
#[derive(Clone, PartialEq, Eq)]
enum WslOnline {
  NotLoaded,
  Loading,
  Ready(Vec<String>),
  Failed(String),
}

/// 分发版设置子层会话：未运行（等确认启动）/ 读取中 / 失败 / 可编辑草稿。
#[cfg(windows)]
#[derive(Clone)]
enum WslSettingsState {
  NotRunning(String),
  Loading(String),
  Failed(String, String),
  Ready(Rc<WslConfDraft>),
}

// signal 要求值类型 PartialEq：草稿内部是信号，相等只按会话阶段+目标判
// （Ready 换草稿必经 Loading 中间态，阶段不同即通知，不会漏更新）。
#[cfg(windows)]
impl PartialEq for WslSettingsState {
  fn eq(&self, other: &Self) -> bool {
    match (self, other) {
      (Self::NotRunning(a), Self::NotRunning(b)) => a == b,
      (Self::Loading(a), Self::Loading(b)) => a == b,
      (Self::Failed(a, a_err), Self::Failed(b, b_err)) => a == b && a_err == b_err,
      (Self::Ready(_), Self::Ready(_)) => true,
      _ => false,
    }
  }
}

/// 可编辑草稿：`original` 是读取原文（保存合并基底），`conf` 是布尔草稿，
/// 文本项各自一个信号（留空 = 删除该键恢复默认）。
#[cfg(windows)]
struct WslConfDraft {
  distro: String,
  original: String,
  conf: Signal<WslConfSettings>,
  user: Signal<String>,
  hostname: Signal<String>,
  boot_command: Signal<String>,
  boot_init_timeout: Signal<String>,
  automount_root: Signal<String>,
  automount_options: Signal<String>,
  automount_cgroups: Signal<String>,
  resize: Signal<String>,
  move_to: Signal<String>,
}

#[cfg(windows)]
impl WslConfDraft {
  fn new(distro: String, original: String) -> Self {
    let conf = zhimaterm_local::wsl::parse_wsl_conf(&original);
    let text = |value: &Option<String>| signal(value.clone().unwrap_or_default());
    Self {
      distro,
      original,
      user: text(&conf.user_default),
      hostname: text(&conf.network_hostname),
      boot_command: text(&conf.boot_command),
      boot_init_timeout: text(&conf.boot_init_timeout),
      automount_root: text(&conf.automount_root),
      automount_options: text(&conf.automount_options),
      automount_cgroups: text(&conf.automount_cgroups),
      resize: signal(String::new()),
      move_to: signal(String::new()),
      conf: signal(conf),
    }
  }
}

/// 页内确认对象（代替 GPUI 叠放 Dialog）。
#[cfg(windows)]
#[derive(Clone, PartialEq)]
enum WslConfirm {
  Delete(String),
  ForceShutdown,
  Move { name: String, location: String },
}

/// `/etc/wsl.conf` 的布尔开关键（toggle 落点）；显示值 = 草稿显式值或官方默认值。
#[cfg(windows)]
#[derive(Clone, Copy)]
enum WslConfBool {
  BootSystemd,
  BootProtectBinfmt,
  NetworkGenerateHosts,
  NetworkGenerateResolvConf,
  InteropEnabled,
  InteropAppendWindowsPath,
  GpuEnabled,
  GpuAppendLibPath,
  TimeUseWindowsTimezone,
  AutomountEnabled,
  AutomountMountFsTab,
  AutomountLdconfig,
}

#[cfg(windows)]
impl WslConfBool {
  fn get(self, conf: &WslConfSettings) -> Option<bool> {
    match self {
      WslConfBool::BootSystemd => conf.boot_systemd,
      WslConfBool::BootProtectBinfmt => conf.boot_protect_binfmt,
      WslConfBool::NetworkGenerateHosts => conf.network_generate_hosts,
      WslConfBool::NetworkGenerateResolvConf => conf.network_generate_resolv_conf,
      WslConfBool::InteropEnabled => conf.interop_enabled,
      WslConfBool::InteropAppendWindowsPath => conf.interop_append_windows_path,
      WslConfBool::GpuEnabled => conf.gpu_enabled,
      WslConfBool::GpuAppendLibPath => conf.gpu_append_lib_path,
      WslConfBool::TimeUseWindowsTimezone => conf.time_use_windows_timezone,
      WslConfBool::AutomountEnabled => conf.automount_enabled,
      WslConfBool::AutomountMountFsTab => conf.automount_mount_fs_tab,
      WslConfBool::AutomountLdconfig => conf.automount_ldconfig,
    }
  }

  fn set(self, conf: &mut WslConfSettings, value: bool) {
    match self {
      WslConfBool::BootSystemd => conf.boot_systemd = Some(value),
      WslConfBool::BootProtectBinfmt => conf.boot_protect_binfmt = Some(value),
      WslConfBool::NetworkGenerateHosts => conf.network_generate_hosts = Some(value),
      WslConfBool::NetworkGenerateResolvConf => conf.network_generate_resolv_conf = Some(value),
      WslConfBool::InteropEnabled => conf.interop_enabled = Some(value),
      WslConfBool::InteropAppendWindowsPath => conf.interop_append_windows_path = Some(value),
      WslConfBool::GpuEnabled => conf.gpu_enabled = Some(value),
      WslConfBool::GpuAppendLibPath => conf.gpu_append_lib_path = Some(value),
      WslConfBool::TimeUseWindowsTimezone => conf.time_use_windows_timezone = Some(value),
      WslConfBool::AutomountEnabled => conf.automount_enabled = Some(value),
      WslConfBool::AutomountMountFsTab => conf.automount_mount_fs_tab = Some(value),
      WslConfBool::AutomountLdconfig => conf.automount_ldconfig = Some(value),
    }
  }

  /// 当前显示值：草稿已设置用实际值，未设置用 WSL 默认值。
  fn display(self, conf: &WslConfSettings) -> bool {
    self.get(conf).unwrap_or_else(|| self.default_value())
  }

  fn is_set(self, conf: &WslConfSettings) -> bool {
    self.get(conf).is_some()
  }

  /// WSL 官方默认值（learn.microsoft.com/windows/wsl/wsl-config）。
  fn default_value(self) -> bool {
    match self {
      WslConfBool::BootSystemd => false,
      WslConfBool::BootProtectBinfmt
      | WslConfBool::NetworkGenerateHosts
      | WslConfBool::NetworkGenerateResolvConf
      | WslConfBool::InteropEnabled
      | WslConfBool::InteropAppendWindowsPath
      | WslConfBool::GpuEnabled
      | WslConfBool::GpuAppendLibPath
      | WslConfBool::TimeUseWindowsTimezone
      | WslConfBool::AutomountEnabled
      | WslConfBool::AutomountMountFsTab
      | WslConfBool::AutomountLdconfig => true,
    }
  }

  /// 翻转草稿：未设置时展示的是默认值，点一下写入相反的显式值；保存时才落键。
  fn toggle(self, conf: &mut WslConfSettings) {
    let value = !self.display(conf);
    self.set(conf, value);
  }
}

/// 分发版设置各项的官网解释（learn.microsoft.com/windows/wsl/wsl-config 中文口径）。
#[cfg(windows)]
mod wsl_conf_docs {
  pub const BOOT_SYSTEMD: &str =
    "在该 Distribution 中使用 systemd 作为 init 系统。需要 WSL 0.67.6 或更高版本，默认值取决于 Distribution。";
  pub const BOOT_COMMAND: &str = "该 Distribution 每次启动时以 root 身份执行的命令，例如 service docker start。其输出不会显示，执行失败也不会终止启动。";
  pub const BOOT_PROTECT_BINFMT: &str = "开启时，WSL 会保留用于 Windows 互操作的 binfmt 注册，systemd 无法将其替换。关闭后注册交由 systemd 管理，可能导致 Distribution 中无法运行 Windows 程序。需要 Windows 11 或 Server 2022。";
  pub const BOOT_INIT_TIMEOUT: &str =
    "WSL 等待 systemd 初始化完成的毫秒数，默认 10000（10 秒）。systemd 服务较多、启动超时的 Distribution 可以调大。";
  pub const NETWORK_GENERATE_HOSTS: &str = "让 WSL 根据 Windows 主机生成 /etc/hosts（主机名与 IP 地址的静态映射）。";
  pub const NETWORK_GENERATE_RESOLV_CONF: &str =
    "让 WSL 使用 Windows 主机的 DNS 服务器生成 /etc/resolv.conf。若要使用自己的 DNS 配置，请关闭此项。";
  pub const NETWORK_HOSTNAME: &str = "该 Distribution 的主机名。默认为 Windows 计算机名。";
  pub const INTEROP_ENABLED: &str = "允许该 Distribution 启动 Windows 可执行文件。需要 Windows 10 1809 或更高版本。";
  pub const INTEROP_APPEND_WINDOWS_PATH: &str =
    "将 Windows 的 PATH 追加到 Linux 的 PATH，以便按名称调用 Windows 程序。";
  pub const GPU_ENABLED: &str = "允许 Linux 应用程序通过准虚拟化访问 Windows GPU。";
  pub const GPU_APPEND_LIB_PATH: &str =
    "GPU 支持开启时，把 /usr/lib/wsl/lib 加入 $PATH，使 Linux 应用能找到 WSL 提供的 GPU 库。";
  pub const TIME_USE_WINDOWS_TIMEZONE: &str = "使该 Distribution 的时区与 Windows 中设置的时区保持一致并同步。";
  pub const AUTOMOUNT_ENABLED: &str =
    "自动将 Windows 固定驱动器（如 C:/、D:/）挂载到挂载根目录下；关闭后仍可手动或通过 fstab 挂载。";
  pub const AUTOMOUNT_MOUNT_FS_TAB: &str = "Distribution 启动时处理 /etc/fstab 中的条目。";
  pub const AUTOMOUNT_ROOT: &str = "Windows 驱动器挂到的目录。默认 /mnt/，因此 C 盘会挂载到 /mnt/c。";
  pub const AUTOMOUNT_OPTIONS: &str = "Windows 驱动器的 DrvFs 选项，以逗号分隔：uid、gid、umask、fmask、dmask、metadata 和 case。若同时设置了 metadata，umask、fmask 和 dmask 不会生效。示例：metadata,uid=1000,gid=1000,umask=22";
  pub const AUTOMOUNT_LDCONFIG: &str =
    "把 Windows 提供的 GPU 库加入动态链接器搜索路径并运行 ldconfig。仅在 WSL2 且开启 GPU 支持时生效。";
  pub const AUTOMOUNT_CGROUPS: &str = "选择 WSL2 挂载的 cgroup 层级：v1 或 v2，默认 v2。仅在容器工具需要旧层级时才改。";
  pub const USER_DEFAULT: &str = "以该用户身份启动首次 WSL 会话。留空 = 使用 Distribution 首次运行时创建的初始用户。";
}

/// Ready 态的分发版设置：wsl.conf 分组开关/文本项 + 管理操作组。
#[cfg(windows)]
fn wsl_conf_ready_body(
  draft: &Rc<WslConfDraft>,
  busy_now: bool,
  execute: &WslExecute,
  settings_notice: Signal<Option<String>>,
  pending_confirm: Signal<Option<WslConfirm>>,
) -> AnyElement {
  use zhimaterm_local::wsl;

  let conf = draft.conf.get();
  let toggle_item = |key: WslConfBool, label: &'static str, desc: &'static str| {
    let draft = draft.clone();
    wsl_bool_item(label, desc, key, &conf, move || {
      draft.conf.update(|current| key.toggle(current));
    })
  };
  let text_item =
    |label: &'static str, desc: &'static str, is_set: bool, placeholder: &'static str, value: Signal<String>| {
      wsl_text_item(label, desc, is_set, placeholder, value)
    };

  let boot = view()
    .flex_col()
    .gap_2()
    .child(toggle_item(
      WslConfBool::BootSystemd,
      "启用 systemd",
      wsl_conf_docs::BOOT_SYSTEMD,
    ))
    .child(text_item(
      "启动命令",
      wsl_conf_docs::BOOT_COMMAND,
      conf.boot_command.is_some(),
      "service docker start",
      draft.boot_command,
    ))
    .child(text_item(
      "systemd 初始化超时（毫秒）",
      wsl_conf_docs::BOOT_INIT_TIMEOUT,
      conf.boot_init_timeout.is_some(),
      "10000",
      draft.boot_init_timeout,
    ))
    .child(toggle_item(
      WslConfBool::BootProtectBinfmt,
      "保护 binfmt 注册",
      wsl_conf_docs::BOOT_PROTECT_BINFMT,
    ));
  let network = view()
    .flex_col()
    .gap_2()
    .child(toggle_item(
      WslConfBool::NetworkGenerateHosts,
      "生成 /etc/hosts",
      wsl_conf_docs::NETWORK_GENERATE_HOSTS,
    ))
    .child(toggle_item(
      WslConfBool::NetworkGenerateResolvConf,
      "生成 /etc/resolv.conf",
      wsl_conf_docs::NETWORK_GENERATE_RESOLV_CONF,
    ))
    .child(text_item(
      "主机名",
      wsl_conf_docs::NETWORK_HOSTNAME,
      conf.network_hostname.is_some(),
      "Windows 计算机名",
      draft.hostname,
    ));
  let interop = view()
    .flex_col()
    .gap_2()
    .child(toggle_item(
      WslConfBool::InteropEnabled,
      "运行 Windows 程序",
      wsl_conf_docs::INTEROP_ENABLED,
    ))
    .child(toggle_item(
      WslConfBool::InteropAppendWindowsPath,
      "追加 Windows PATH",
      wsl_conf_docs::INTEROP_APPEND_WINDOWS_PATH,
    ));
  let automount = view()
    .flex_col()
    .gap_2()
    .child(toggle_item(
      WslConfBool::AutomountEnabled,
      "挂载 Windows 驱动器",
      wsl_conf_docs::AUTOMOUNT_ENABLED,
    ))
    .child(toggle_item(
      WslConfBool::AutomountMountFsTab,
      "处理 /etc/fstab",
      wsl_conf_docs::AUTOMOUNT_MOUNT_FS_TAB,
    ))
    .child(text_item(
      "挂载根目录",
      wsl_conf_docs::AUTOMOUNT_ROOT,
      conf.automount_root.is_some(),
      "/mnt/",
      draft.automount_root,
    ))
    .child(text_item(
      "挂载选项",
      wsl_conf_docs::AUTOMOUNT_OPTIONS,
      conf.automount_options.is_some(),
      "metadata,uid=1000,gid=1000,umask=22",
      draft.automount_options,
    ))
    .child(toggle_item(
      WslConfBool::AutomountLdconfig,
      "GPU 库加入链接路径",
      wsl_conf_docs::AUTOMOUNT_LDCONFIG,
    ))
    .child(text_item(
      "cgroup 层级（v1 / v2）",
      wsl_conf_docs::AUTOMOUNT_CGROUPS,
      conf.automount_cgroups.is_some(),
      "v2",
      draft.automount_cgroups,
    ));
  let gpu = view()
    .flex_col()
    .gap_2()
    .child(toggle_item(
      WslConfBool::GpuEnabled,
      "GPU 加速",
      wsl_conf_docs::GPU_ENABLED,
    ))
    .child(toggle_item(
      WslConfBool::GpuAppendLibPath,
      "GPU 库加入 PATH",
      wsl_conf_docs::GPU_APPEND_LIB_PATH,
    ));
  let time = view().flex_col().gap_2().child(toggle_item(
    WslConfBool::TimeUseWindowsTimezone,
    "使用 Windows 时区",
    wsl_conf_docs::TIME_USE_WINDOWS_TIMEZONE,
  ));
  let user_group = view().flex_col().gap_2().child(text_item(
    "默认用户",
    wsl_conf_docs::USER_DEFAULT,
    conf.user_default.is_some(),
    "tester",
    draft.user,
  ));

  // 管理操作组（wsl --manage）：独立执行，不等保存；执行完成回列表页
  let name = draft.distro.clone();
  let sparse_on = {
    let execute = execute.clone();
    let name = name.clone();
    move || {
      let label = format!("设置 {name} 磁盘为稀疏");
      let message_text = format!("{label}完成");
      let name = name.clone();
      execute(
        label,
        Some(message_text),
        Box::new(move || wsl::manage_set_sparse(&name, true).map(|_| ())),
      );
    }
  };
  let sparse_off = {
    let execute = execute.clone();
    let name = name.clone();
    move || {
      let label = format!("设置 {name} 磁盘为非稀疏");
      let message_text = format!("{label}完成");
      let name = name.clone();
      execute(
        label,
        Some(message_text),
        Box::new(move || wsl::manage_set_sparse(&name, false).map(|_| ())),
      );
    }
  };
  let resize_target = draft.resize;
  let submit_resize = {
    let execute = execute.clone();
    let name = name.clone();
    move || {
      let size = resize_target.get_untracked().trim().to_owned();
      if size.is_empty() {
        settings_notice.set(Some("目标大小不能为空（如 512GB）".to_owned()));
        return;
      }
      settings_notice.set(None);
      let label = format!("调整 {name} 磁盘为 {size}");
      let message_text = format!("{label}完成");
      let name = name.clone();
      execute(
        label,
        Some(message_text),
        Box::new(move || wsl::manage_resize(&name, &size).map(|_| ())),
      );
    }
  };
  let move_target = draft.move_to;
  let submit_move = {
    let name = name.clone();
    move || {
      let location = move_target.get_untracked().trim().to_owned();
      if location.is_empty() {
        settings_notice.set(Some("目标位置不能为空".to_owned()));
        return;
      }
      settings_notice.set(None);
      pending_confirm.set(Some(WslConfirm::Move {
        name: name.clone(),
        location,
      }));
    }
  };
  let manage = view()
    .flex_col()
    .gap_2()
    .child(
      view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
          text("稀疏 VHD（自动回收磁盘空间）：")
            .text_size(ui_text(10.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
        )
        .child(wsl_row_button("设为稀疏", false, !busy_now, sparse_on))
        .child(wsl_row_button("设为非稀疏", false, !busy_now, sparse_off)),
    )
    .child(
      view()
        .flex_row()
        .items_end()
        .gap_2()
        .child(
          view().flex_1().min_w(px(0.0)).child(stacked(
            "磁盘大小（如 512GB）",
            text_input("512GB")
              .value(resize_target)
              .on_change(move |text: &str| resize_target.set(text.to_owned())),
          )),
        )
        .child(wsl_row_button("调整", false, !busy_now, submit_resize)),
    )
    .child(
      view()
        .flex_row()
        .items_end()
        .gap_2()
        .child(
          view().flex_1().min_w(px(0.0)).child(stacked(
            "移动到新位置",
            text_input(r"D:\wsl\new-home")
              .value(move_target)
              .on_change(move |text: &str| move_target.set(text.to_owned())),
          )),
        )
        .child(wsl_row_button("移动", false, !busy_now, submit_move)),
    );

  let group = |title: &'static str, body: AnyElement| {
    view()
      .flex_col()
      .gap_2()
      .child(section(title))
      .child(body)
      .into_element()
  };
  view()
    .flex_col()
    .gap_3()
    .child(group("启动", boot.into_element()))
    .child(wsl_hdivider())
    .child(group("网络", network.into_element()))
    .child(wsl_hdivider())
    .child(group("互操作", interop.into_element()))
    .child(wsl_hdivider())
    .child(group("自动挂载", automount.into_element()))
    .child(wsl_hdivider())
    .child(group("GPU", gpu.into_element()))
    .child(wsl_hdivider())
    .child(group("时间", time.into_element()))
    .child(wsl_hdivider())
    .child(group("用户", user_group.into_element()))
    .child(wsl_hdivider())
    .child(group("管理操作", manage.into_element()))
    .children(settings_notice.get().map(|notice| banner(notice, true).into_element()))
    .into_element()
}

/// 「默认」徽标：名称右侧小字，表示当前值是 WSL 默认值而非显式设置。
#[cfg(windows)]
fn wsl_default_badge() -> AnyElement {
  view()
    .flex_none()
    .px(px(5.0))
    .py(px(1.0))
    .rounded(px(4.0))
    .border_1()
    .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
    .child(
      text("默认")
        .text_size(ui_text(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .into_element()
}

/// 默认分发版 tag：紧贴名称右侧，运行状态 chip 与之并排。
#[cfg(windows)]
fn wsl_default_tag() -> AnyElement {
  view()
    .flex_none()
    .px(px(5.0))
    .py(px(1.0))
    .rounded(px(3.0))
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_success))
    .child(text("默认").text_size(ui_text(10.0)).text_color(move || {
      color(zhimaterm_base::theme::readable_on(
        zhimaterm_ui::theme::tokens().bg_success,
      ))
    }))
    .into_element()
}

/// 运行状态 chip：运行中绿底、已停止灰底，一眼可辨。
#[cfg(windows)]
fn wsl_status_chip(running: bool) -> AnyElement {
  view()
    .flex_none()
    .px(px(5.0))
    .py(px(1.0))
    .rounded(px(3.0))
    .bg(move || {
      color(if running {
        zhimaterm_ui::theme::tokens().bg_success
      } else {
        zhimaterm_ui::theme::tokens().bg_row
      })
    })
    .child(
      text(if running { "运行中" } else { "已停止" })
        .text_size(ui_text(10.0))
        .text_color(move || {
          color(if running {
            zhimaterm_base::theme::readable_on(zhimaterm_ui::theme::tokens().bg_success)
          } else {
            zhimaterm_ui::theme::tokens().fg_muted
          })
        }),
    )
    .into_element()
}

/// 自绘开关：胶囊+圆点，激活时 accent 底圆点居右；样式只由当前值决定
/// （未显式设置时展示默认值同样实色，「默认」由徽标标注）。
#[cfg(windows)]
fn wsl_toggle(active: bool, on_press: impl Fn() + 'static) -> AnyElement {
  let pill = view()
    .w(px(30.0))
    .h(px(16.0))
    .flex_none()
    .flex_row()
    .items_center()
    .px(px(2.0))
    .rounded(px(8.0))
    .border_1()
    .border_color(move || {
      color(if active {
        zhimaterm_ui::theme::tokens().bg_accent
      } else {
        zhimaterm_ui::theme::tokens().border_control
      })
    })
    .bg(move || {
      color(if active {
        zhimaterm_ui::theme::tokens().bg_accent
      } else {
        zhimaterm_ui::theme::tokens().bg_row
      })
    })
    .role(nsh_core::AccessibilityRole::Button)
    .on_press(on_press);
  let pill = if active { pill.justify_end() } else { pill };
  pill
    .child(view().size(px(10.0)).rounded_full().bg(move || {
      color(if active {
        zhimaterm_base::theme::readable_on(zhimaterm_ui::theme::tokens().bg_accent)
      } else {
        zhimaterm_ui::theme::tokens().fg_muted
      })
    }))
    .into_element()
}

/// 一项布尔设置：开关+名称一行，下方官网解释与设置状态行。
#[cfg(windows)]
fn wsl_bool_item(
  label: &'static str,
  desc: &'static str,
  key: WslConfBool,
  conf: &WslConfSettings,
  on_toggle: impl Fn() + 'static,
) -> AnyElement {
  let value = key.display(conf);
  let is_set = key.is_set(conf);
  view()
    .flex_col()
    .gap(px(2.0))
    .child(
      view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(wsl_toggle(value, on_toggle))
        .child(
          text(label)
            .text_size(ui_text(11.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
        )
        .children((!is_set).then(wsl_default_badge)),
    )
    .child(
      text(desc)
        .text_size(ui_text(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .child(
      text(if is_set {
        "已设置（保存后写入 wsl.conf）"
      } else {
        "未设置 — 默认值临时生效，点击覆盖"
      })
      .text_size(ui_text(10.0))
      .text_color(move || color(zhimaterm_ui::theme::tokens().fg_faint)),
    )
    .into_element()
}

/// 一项文本设置：标签（+默认徽标）+ 输入框 + 官网解释；已设置时状态行独占一行。
#[cfg(windows)]
fn wsl_text_item(
  label: &'static str,
  desc: &'static str,
  is_set: bool,
  placeholder: &'static str,
  value: Signal<String>,
) -> AnyElement {
  view()
    .flex_col()
    .gap(px(2.0))
    .child(
      view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
          text(label)
            .text_size(ui_text(11.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
        )
        .children((!is_set).then(wsl_default_badge)),
    )
    .child(
      text_input(placeholder)
        .value(value)
        .on_change(move |text: &str| value.set(text.to_owned())),
    )
    .child(
      text(desc)
        .text_size(ui_text(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .children(is_set.then(|| {
      text("已设置（保存后写入 wsl.conf）")
        .text_size(ui_text(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_faint))
        .into_element()
    }))
    .into_element()
}

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum WslButtonKind {
  Primary,
  Secondary,
  Danger,
}

/// 管理页动作按钮：三档配色，禁用态统一降为灰（点击另由 enabled 守卫）。
#[cfg(windows)]
fn wsl_action_button(
  label: &'static str,
  kind: WslButtonKind,
  enabled: bool,
  on_press: impl Fn() + 'static,
) -> AnyElement {
  view()
    .h(px(26.0))
    .px(px(10.0))
    .flex_none()
    .items_center()
    .justify_center()
    .rounded(px(5.0))
    .border_1()
    .border_color(move || {
      color(if !enabled {
        zhimaterm_ui::theme::tokens().border_subtle
      } else {
        match kind {
          WslButtonKind::Primary => zhimaterm_ui::theme::tokens().bg_accent,
          WslButtonKind::Danger => zhimaterm_ui::theme::tokens().border_subtle,
          WslButtonKind::Secondary => zhimaterm_ui::theme::tokens().border_control,
        }
      })
    })
    .bg(move || {
      color(if !enabled {
        zhimaterm_ui::theme::tokens().bg_row
      } else {
        match kind {
          WslButtonKind::Primary => zhimaterm_ui::theme::tokens().bg_accent,
          WslButtonKind::Secondary => zhimaterm_ui::theme::tokens().bg_panel,
          WslButtonKind::Danger => zhimaterm_ui::theme::tokens().bg_danger,
        }
      })
    })
    .hover(move |s| if enabled { s.opacity(0.85) } else { s })
    .accessibility_state(move || nsh_core::AccessibilityState {
      disabled: !enabled,
      ..nsh_core::AccessibilityState::default()
    })
    .role(nsh_core::AccessibilityRole::Button)
    .label(label)
    .on_press(move || {
      if enabled {
        on_press();
      }
    })
    .child(text(label).text_size(ui_text(12.0)).text_color(move || {
      color(if !enabled {
        zhimaterm_ui::theme::tokens().fg_muted
      } else {
        match kind {
          WslButtonKind::Primary => zhimaterm_base::theme::readable_on(zhimaterm_ui::theme::tokens().bg_accent),
          WslButtonKind::Secondary => zhimaterm_ui::theme::tokens().fg,
          // danger_text 是对面板底调的；彩底文字用 readable_on 保对比。
          WslButtonKind::Danger => zhimaterm_base::theme::readable_on(zhimaterm_ui::theme::tokens().bg_danger),
        }
      })
    }))
    .into_element()
}

/// 行操作小按钮：危险项（删除）红字；禁用（忙碌中）只降视觉不触发。
#[cfg(windows)]
fn wsl_row_button(label: &'static str, danger: bool, enabled: bool, on_press: impl Fn() + 'static) -> AnyElement {
  view()
    .h(px(22.0))
    .px(px(8.0))
    .flex_none()
    .items_center()
    .justify_center()
    .rounded(px(4.0))
    .border_1()
    .border_color(move || {
      color(if !enabled || danger {
        zhimaterm_ui::theme::tokens().border_subtle
      } else {
        // 与 secondary_button 同档：小按钮描边走 control 档。
        zhimaterm_ui::theme::tokens().border_control
      })
    })
    .hover(move |s| if enabled { s.opacity(0.85) } else { s })
    .accessibility_state(move || nsh_core::AccessibilityState {
      disabled: !enabled,
      ..nsh_core::AccessibilityState::default()
    })
    .role(nsh_core::AccessibilityRole::Button)
    .label(label)
    .on_press(move || {
      if enabled {
        on_press();
      }
    })
    .child(text(label).text_size(ui_text(10.0)).text_color(move || {
      color(match (enabled, danger) {
        (false, _) => zhimaterm_ui::theme::tokens().fg_muted,
        (true, false) => zhimaterm_ui::theme::tokens().fg_secondary,
        (true, true) => zhimaterm_ui::theme::tokens().danger_text,
      })
    }))
    .into_element()
}

#[cfg(windows)]
fn wsl_vdivider() -> AnyElement {
  v_divider().into_element()
}

#[cfg(windows)]
fn wsl_hdivider() -> AnyElement {
  h_divider().into_element()
}

/// 待确认操作的页脚参数：文案、确认按钮文字、是否危险档。
#[cfg(windows)]
fn wsl_confirm_copy(confirm: &WslConfirm) -> (String, &'static str, bool) {
  match confirm {
    WslConfirm::Delete(name) => (
      format!("删除 {name} 后，它的全部数据、设置与软件将永久丢失，且不可恢复。"),
      "删除",
      true,
    ),
    WslConfirm::ForceShutdown => (
      "即使有操作在执行也终止 WSL2 虚拟机，正在写入的数据可能丢失。".to_owned(),
      "强制关闭",
      true,
    ),
    WslConfirm::Move { name, location } => (
      format!("把 {name} 的磁盘移动到 {location}，Distribution 需处于停止状态；耗时取决于数据量与目标盘速度。"),
      "移动",
      false,
    ),
  }
}

/// 页脚状态文案的配色档：进行中 / 结果提示 / 失败与危险警示。
#[cfg(windows)]
enum WslStatusTone {
  Busy,
  Notice,
  Danger,
}

/// 页脚左侧状态槽：有内容时占满按钮左侧余量（长文案换行不挤压按钮），
/// 空闲时留空弹簧；两种形态下按钮都贴右缘，状态出现/消失不引起跳动。
#[cfg(windows)]
fn wsl_footer_status(status: Option<(String, WslStatusTone)>) -> AnyElement {
  let Some((value, tone)) = status else {
    return view().flex_1().into_element();
  };
  view()
    .flex_1()
    .min_w(px(0.0))
    .child(text(value).text_size(ui_text(11.0)).text_color(move || {
      color(match tone {
        WslStatusTone::Busy => zhimaterm_ui::theme::tokens().fg_secondary,
        WslStatusTone::Notice => zhimaterm_ui::theme::tokens().warn,
        WslStatusTone::Danger => zhimaterm_ui::theme::tokens().danger_text,
      })
    }))
    .into_element()
}

/// 页脚待确认按钮组：取消放回原状态，确认执行对应操作。父级 dynamic 已
/// 订阅 pending_confirm，这里读未跟踪值即可与文案同帧更新。
#[cfg(windows)]
fn wsl_confirm_actions(pending_confirm: Signal<Option<WslConfirm>>, confirm_pending: Rc<dyn Fn()>) -> AnyElement {
  let (_, label, danger) = pending_confirm
    .get_untracked()
    .as_ref()
    .map(wsl_confirm_copy)
    .unwrap_or_default();
  view()
    .flex_row()
    .items_center()
    .gap_2()
    .child(secondary_button("取消", move || pending_confirm.set(None)))
    .child(wsl_action_button(
      label,
      if danger {
        WslButtonKind::Danger
      } else {
        WslButtonKind::Primary
      },
      true,
      move || confirm_pending(),
    ))
    .into_element()
}

/// `wsl --version` 前两行拆开：WSL 版本一行、内核版本一行（GPUI 基线的
/// 两行形态，ADR-073 修订）；内核行缺失时只给 WSL 版本。
#[cfg(windows)]
fn wsl_version_summary(output: &str) -> Option<(String, Option<String>)> {
  let lines: Vec<&str> = output
    .lines()
    .map(str::trim)
    .filter(|line| !line.is_empty())
    .take(2)
    .collect();
  let first: String = (*lines.first()?).to_owned();
  let kernel = lines.get(1).map(|line| (*line).to_owned());
  Some((first, kernel))
}

#[cfg(not(windows))]
fn wsl_manager_modal() -> impl IntoElement {
  view()
}

#[derive(Clone, PartialEq, Props)]
pub struct ForwardFormModalProps {
  pub entry: usize,
}

#[component]
fn ForwardFormModal(props: ForwardFormModalProps) -> impl IntoElement {
  use zhimaterm_connections::forward_rules::ForwardKind;

  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let entry_id = props.entry;
  let kind = signal(ForwardKind::Local);
  let all_interfaces = signal(false);
  let listen_port = signal("8080".to_owned());
  let target_host = signal("127.0.0.1".to_owned());
  let target_port = signal("80".to_owned());
  let error = signal(None::<String>);
  let close_state = state.clone();
  let save_state = state.clone();
  let submit = move || {
    let flow = match zhimaterm_connections::forward_rules::build_flow(
      kind.get(),
      all_interfaces.get(),
      &listen_port.get(),
      &target_host.get(),
      &target_port.get(),
    ) {
      Ok(flow) => flow,
      Err(message) => {
        error.set(Some(message));
        return;
      }
    };
    match save_state.add_forward(entry_id, flow) {
      Ok(()) => {
        if save_state
          .entry_by_id(entry_id)
          .is_some_and(|entry| entry.forward_save.get_untracked())
          && let Err(message) = save_state.persist_forwards(entry_id)
        {
          save_state.set_toast(message);
        }
        save_state.modal.set(Modal::None);
      }
      Err(message) => error.set(Some(message)),
    }
  };
  let enter = submit.clone();
  on_key_with(
    "enter",
    nsh_core::element::KeyOptions {
      when: nsh_core::keymap::When::Always,
      ..Default::default()
    },
    move |_| enter(),
  );
  overlay(
    {
      let state = state.clone();
      move || state.modal.set(Modal::None)
    },
    modal_card(
      "新增端口转发",
      view()
        .flex_col()
        .gap_2()
        .child(stacked(
          "类型",
          view()
            .flex_row()
            .gap_1()
            .p(px(2.0))
            .rounded(px(5.0))
            .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
            .children(
              ForwardKind::ALL
                .iter()
                .copied()
                .map(|each| segment(each.label(), move || kind.get() == each, move || kind.set(each)).into_element()),
            ),
        ))
        .child(stacked(
          "监听端口",
          text_input("8080")
            .h(px(30.0))
            .value(listen_port)
            .on_change(move |text: &str| listen_port.set(text.to_owned())),
        ))
        .child(when(
          move || kind.get().listens_locally(),
          move || {
            stacked(
              "监听地址",
              view()
                .flex_row()
                .gap_1()
                .child(segment(
                  "127.0.0.1",
                  move || !all_interfaces.get(),
                  move || all_interfaces.set(false),
                ))
                .child(segment(
                  "0.0.0.0",
                  move || all_interfaces.get(),
                  move || all_interfaces.set(true),
                )),
            )
          },
        ))
        .child(when(
          move || kind.get().needs_target(),
          move || {
            view()
              .flex_row()
              .gap_2()
              .child(half(stacked(
                "目标主机",
                text_input("127.0.0.1")
                  .h(px(30.0))
                  .value(target_host)
                  .on_change(move |text: &str| target_host.set(text.to_owned())),
              )))
              .child(half(stacked(
                "目标端口",
                text_input("80")
                  .h(px(30.0))
                  .value(target_port)
                  .on_change(move |text: &str| target_port.set(text.to_owned())),
              )))
          },
        ))
        .child(dynamic(move || match error.get() {
          Some(message) => error_text(message).into_element(),
          None => view().into_element(),
        })),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", move || close_state.modal.set(Modal::None)))
        .child(primary_button("添加", submit)),
    ),
  )
}

#[derive(Clone, PartialEq, Props)]
pub struct RenameTabModalProps {
  pub tab: usize,
}

#[component]
fn RenameTabModal(props: RenameTabModalProps) -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let tab_id = props.tab;
  let Some(tab) = state.tabs.get().into_iter().find(|tab| tab.id == tab_id) else {
    return view().into_element();
  };
  let name = signal(tab.name.get_untracked().unwrap_or_default());
  let close_state = state.clone();
  let apply_state = state.clone();
  let apply = move || {
    apply_state.rename_tab(tab_id, &name.get());
    apply_state.modal.set(Modal::None);
  };
  let enter = apply.clone();
  on_key_with(
    "enter",
    nsh_core::element::KeyOptions {
      when: nsh_core::keymap::When::Always,
      ..Default::default()
    },
    move |_| enter(),
  );
  overlay(
    {
      let state = state.clone();
      move || state.modal.set(Modal::None)
    },
    modal_card(
      "重命名会话",
      view().flex_col().gap_2().child(
        text_input("留空 = 自动标题")
          .h(px(30.0))
          .value(name)
          .on_change(move |text: &str| name.set(text.to_owned())),
      ),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", move || close_state.modal.set(Modal::None)))
        .child(primary_button("重命名 ↵", apply)),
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
          .text_size(ui_text(11.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
        )
        .children(sources.into_iter().map(|source| {
          text(source)
            .text_size(ui_text(10.0))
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
  kv_row(label, value).into_element()
}

/// 重命名远端条目（ADR-002 / GPUI 基线）：模态里「源 → 新名」都看得见；
/// 目标已存在即报错（由引擎保证），这里只做名字合法性校验。
fn sftp_rename_modal(state: Rc<AppState>, entry_id: usize, row: RemoteRow) -> AnyElement {
  let name = signal(row.name.clone());
  let error = signal(None::<String>);
  let close_state = state.clone();
  let display_path = row.path.display().to_string();
  let apply = move || {
    let input = name.get();
    let Some(name_text) = crate::state::valid_remote_name(&input) else {
      error.set(Some("名称不能为空，也不能包含 / 或 \\".into()));
      return;
    };
    let Some(sftp) = state.entry_by_id(entry_id).and_then(|entry| {
      entry.sftp_ready.get();
      entry.sftp()
    }) else {
      return;
    };
    let parent = row
      .path
      .parent()
      .map(std::path::Path::to_path_buf)
      .unwrap_or_else(|| PathBuf::from("/"));
    let to = zhimaterm_session::sftp::remote_join(&parent, name_text);
    let state = state.clone();
    let error = error;
    let from = row.path.clone();
    spawn(async move {
      match sftp.rename(from, to).await {
        Ok(()) => {
          state.sftp_view(entry_id).refresh.update(|tick| *tick += 1);
          state.modal.set(Modal::None);
        }
        Err(message) => error.set(Some(message)),
      }
    });
  };
  let enter = apply.clone();
  on_key_with(
    "enter",
    nsh_core::element::KeyOptions {
      when: nsh_core::keymap::When::Always,
      ..Default::default()
    },
    move |_| enter(),
  );
  // 输入框预填当前名，进模态即聚焦可改。
  let input_ref = element_ref();
  {
    let focus_input = input_ref;
    spawn(async move {
      next_frame().await;
      focus_input.focus();
    });
  }
  let close = move || close_state.modal.set(Modal::None);
  overlay(
    {
      let close = close.clone();
      move || close()
    },
    modal_card(
      "重命名",
      view()
        .flex_col()
        .gap_2()
        .child(
          text(format!("{display_path} →"))
            .text_size(ui_text(10.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
        )
        .child(
          text_input("新名称")
            .element_ref(&input_ref)
            .h(px(30.0))
            .value(name)
            .on_change(move |text: &str| name.set(text.to_owned())),
        )
        // 错误在自己的 region 里读：裸读会让 ModalLayer 的外层 region 重跑，
        // 信号随模态重建归零，错误文本一帧即失、输入与焦点也被重置。
        .child(dynamic(move || match error.get() {
          Some(message) => error_text(message).into_element(),
          None => view().into_element(),
        })),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", close))
        .child(primary_button("重命名 ↵", apply)),
    ),
  )
}

/// 新建远端目录（ADR-002 / GPUI 基线）：模态内命名，落到当前路径；
/// 目标已存在由引擎报错，这里只做名字合法性校验。
fn sftp_mkdir_modal(state: Rc<AppState>, entry_id: usize) -> AnyElement {
  let name = signal(String::new());
  let error = signal(None::<String>);
  let close_state = state.clone();
  let apply = move || {
    let input = name.get();
    let Some(name_text) = crate::state::valid_remote_name(&input) else {
      error.set(Some("名称不能为空，也不能包含 / 或 \\".into()));
      return;
    };
    let Some(sftp) = state.entry_by_id(entry_id).and_then(|entry| {
      entry.sftp_ready.get();
      entry.sftp()
    }) else {
      return;
    };
    let current = state.sftp_view(entry_id).path.get();
    let to = zhimaterm_session::sftp::remote_join(&current, name_text);
    let state = state.clone();
    let error = error;
    spawn(async move {
      match sftp.mkdir(to, 0o755).await {
        Ok(()) => {
          state.sftp_view(entry_id).refresh.update(|tick| *tick += 1);
          state.modal.set(Modal::None);
        }
        // 失败留在模态里（多半是目标已存在）：可直接改名重试。
        Err(message) => error.set(Some(message)),
      }
    });
  };
  let enter = apply.clone();
  on_key_with(
    "enter",
    nsh_core::element::KeyOptions {
      when: nsh_core::keymap::When::Always,
      ..Default::default()
    },
    move |_| enter(),
  );
  let input_ref = element_ref();
  {
    spawn(async move {
      next_frame().await;
      input_ref.focus();
    });
  }
  let close = move || close_state.modal.set(Modal::None);
  overlay(
    {
      let close = close.clone();
      move || close()
    },
    modal_card(
      "新建文件夹",
      view()
        .flex_col()
        .gap_2()
        .child(
          text_input("文件夹名称")
            .element_ref(&input_ref)
            .h(px(30.0))
            .value(name)
            .on_change(move |text: &str| name.set(text.to_owned())),
        )
        // 错误在自己的 region 里读：裸读会让 ModalLayer 的外层 region 重跑，
        // 信号随模态重建归零，错误文本一帧即失、输入与焦点也被重置。
        .child(dynamic(move || match error.get() {
          Some(message) => error_text(message).into_element(),
          None => view().into_element(),
        })),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", close))
        .child(primary_button("创建 ↵", apply)),
    ),
  )
}

/// 删除远端条目的确认（ADR-002）：文件/空目录直接删，非空目录递归；
/// 目标与后果都看得见再动手。
fn sftp_delete_modal(state: Rc<AppState>, entry_id: usize, row: RemoteRow) -> AnyElement {
  let close_state = state.clone();
  let apply_state = state.clone();
  let name = row.name.clone();
  let remote = row.path.display().to_string();
  let is_dir = row.is_dir;
  let error = signal(None::<String>);
  let warning = if is_dir {
    "目录及其全部内容将被递归删除，无法恢复。"
  } else {
    "文件将被删除，无法恢复。"
  };
  let apply = move || {
    let Some(sftp) = apply_state.entry_by_id(entry_id).and_then(|entry| {
      entry.sftp_ready.get();
      entry.sftp()
    }) else {
      return;
    };
    let apply_state = apply_state.clone();
    let error = error;
    let remote = row.path.clone();
    spawn(async move {
      let result = if is_dir {
        match sftp.list(remote.clone()).await {
          Ok(entries) if entries.iter().all(|entry| entry.name == "." || entry.name == "..") => {
            sftp.remove_dir(remote.clone()).await
          }
          Ok(_) => sftp.start_delete_tree(remote.clone()).await.map(|_| ()),
          Err(message) => Err(message),
        }
      } else {
        sftp.remove_file(remote.clone()).await
      };
      match result {
        Ok(()) => {
          apply_state.sftp_view(entry_id).refresh.update(|tick| *tick += 1);
          apply_state.modal.set(Modal::None);
        }
        // 失败留在模态里：错误显示在确认卡内，用户可直接重试。
        Err(message) => error.set(Some(message)),
      }
    });
  };
  let close = move || close_state.modal.set(Modal::None);
  overlay(
    {
      let close = close.clone();
      move || close()
    },
    modal_card(
      if is_dir { "删除目录" } else { "删除文件" },
      view()
        .flex_col()
        .gap_2()
        .child(
          text(name)
            .text_size(ui_text(12.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
        )
        .child(
          text(remote)
            .text_size(ui_text(10.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
        )
        .child(
          text(warning)
            .text_size(ui_text(11.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
        )
        // 错误在自己的 region 里读：裸读会让 ModalLayer 的外层 region 重跑，
        // 信号随模态重建归零，错误文本一帧即失、输入与焦点也被重置。
        .child(dynamic(move || match error.get() {
          Some(message) => error_text(message).into_element(),
          None => view().into_element(),
        })),
      view()
        .flex_row()
        .gap_2()
        .child(secondary_button("取消", close))
        .child(primary_button("删除", apply)),
    ),
  )
}

#[cfg(all(test, windows))]
mod tests {
  use super::{WslConfBool, wsl_version_summary};
  use zhimaterm_local::wsl::WslConfSettings;

  #[test]
  fn wsl_version_summary_splits_the_first_two_lines() {
    let output = "WSL 版本： 2.7.14.0\r\n内核版本： 6.18.33.2-2\r\nWindows 版本： 10.0.1\r\n";
    assert_eq!(
      wsl_version_summary(output),
      Some((
        "WSL 版本： 2.7.14.0".to_owned(),
        Some("内核版本： 6.18.33.2-2".to_owned())
      ))
    );
  }

  #[test]
  fn wsl_version_summary_falls_back_to_what_exists() {
    assert_eq!(
      wsl_version_summary("2.7.14.0\n"),
      Some(("2.7.14.0".to_owned(), None)),
      "内核行缺失时只给 WSL 版本"
    );
    assert_eq!(wsl_version_summary(" \r\n"), None);
  }

  /// 未设置的键按官方默认值展示（systemd 默认关，其余默认开），且不算已设置。
  #[test]
  fn conf_bool_display_uses_official_defaults() {
    let conf = WslConfSettings::default();
    assert!(!WslConfBool::BootSystemd.display(&conf));
    assert!(WslConfBool::InteropEnabled.display(&conf));
    assert!(WslConfBool::AutomountLdconfig.display(&conf));
    assert!(!WslConfBool::GpuEnabled.is_set(&conf));
  }

  /// 点击未设置的开关 = 写入与默认值相反的显式值；再点翻转回去。
  #[test]
  fn conf_bool_toggle_writes_explicit_opposite() {
    let mut conf = WslConfSettings::default();
    WslConfBool::BootSystemd.toggle(&mut conf);
    assert_eq!(conf.boot_systemd, Some(true));
    assert!(WslConfBool::BootSystemd.is_set(&conf));
    WslConfBool::InteropEnabled.toggle(&mut conf);
    assert_eq!(conf.interop_enabled, Some(false));
    WslConfBool::InteropEnabled.toggle(&mut conf);
    assert_eq!(conf.interop_enabled, Some(true));
  }
}
