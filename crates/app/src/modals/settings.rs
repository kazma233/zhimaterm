//! 设置模态：基本/终端/会话/AI 四类导航、下拉、分区校验与恢复默认。
//! 下拉浮层外观（select_popup_style）在此接线，WSL 安装页复用同一口径。

use crate::icons;
use crate::settings::{self, SettingsValues};
use crate::state::{AppState, Modal};
use nsh_base::{OpenChangeReason, SelectEntry, SelectEvent, SelectItem, button, select};
use nsh_core::prelude::*;
use std::rc::Rc;
use zhimaterm_session::agent_hook::AgentHookTool;
use zhimaterm_session::agent_hook_install::{self, HookInstallState, HookIntegrationStatus};
use zhimaterm_terminal::backend::BackendKind;
use zhimaterm_ui::scale::{
  CONTROL_MD, ControlMotion, PRESS_SCALE, ROW_TALL, focus_ring, radius, radius_lg, radius_sm, text_body, text_caption,
  text_meta, text_title,
};
use zhimaterm_ui::widgets::{
  SELECT_ITEM_CLASS, SELECT_LIST_CLASS, TextInput, banner, chip_button, color, error_text, icon, info_hint, nav_item,
  note, primary_button, secondary_button, select_popup_style, text_input_labeled,
};

use super::{check_row_hint, field_label, half, overlay, stacked, stacked_hint};

const TRACE_LOG_LABEL: &str = "排查日志";
const DIAGNOSTICS_DIR_LABEL: &str = "诊断目录";
const TRACE_LOG_HINT: &str = "把切标签、开关会话、开浮层这些界面动作记进日志，排查闪退与状态错乱用\n功能开：界面动作的进出逐条写入诊断目录的应用日志，重现问题后把日志发出来即可定位\n功能关闭：不记录动作序列；闪退报告仍带崩溃时的动作快照";
const DIAGNOSTICS_DIR_HINT: &str =
  "应用与崩溃日志保存在哪里；点击路径用系统文件管理器打开\n排查日志开关写在同一份应用日志里，闪退报告单列一份";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsSection {
  Basic,
  Terminal,
  Session,
  Ai,
}

impl SettingsSection {
  const ALL: [SettingsSection; 4] = [
    SettingsSection::Basic,
    SettingsSection::Terminal,
    SettingsSection::Session,
    SettingsSection::Ai,
  ];

  fn label(self) -> &'static str {
    match self {
      SettingsSection::Basic => "基本",
      SettingsSection::Terminal => "终端",
      SettingsSection::Session => "会话",
      SettingsSection::Ai => "AI",
    }
  }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FormError {
  section: SettingsSection,
  message: String,
}

impl FormError {
  fn new(section: SettingsSection, message: impl Into<String>) -> Self {
    Self {
      section,
      message: message.into(),
    }
  }
}

fn validate_in<T>(section: SettingsSection, result: Result<T, String>) -> Result<T, FormError> {
  result.map_err(|message| FormError::new(section, message))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsSelect {
  TerminalFont,
  UiFont,
  Shell,
  Editor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsTextField {
  UiFontSize,
  TerminalFontSize,
  FontFeatures,
  ScrollingHistory,
  CustomEditorPath,
  CustomShellPath,
  DefaultWorkdir,
}

impl SettingsTextField {
  #[cfg(test)]
  const ALL: [Self; 7] = [
    Self::UiFontSize,
    Self::TerminalFontSize,
    Self::FontFeatures,
    Self::ScrollingHistory,
    Self::CustomEditorPath,
    Self::CustomShellPath,
    Self::DefaultWorkdir,
  ];

  fn label(self) -> &'static str {
    match self {
      Self::UiFontSize => "界面字号",
      Self::TerminalFontSize => "终端字号",
      Self::FontFeatures => "字体特性",
      Self::ScrollingHistory => "滚动历史行数",
      Self::CustomEditorPath => "自定义编辑器路径",
      Self::CustomShellPath => "自定义 Shell 路径",
      Self::DefaultWorkdir => "默认工作目录",
    }
  }

  fn section(self) -> SettingsSection {
    match self {
      Self::UiFontSize | Self::CustomEditorPath => SettingsSection::Basic,
      Self::TerminalFontSize | Self::FontFeatures | Self::ScrollingHistory => SettingsSection::Terminal,
      Self::CustomShellPath | Self::DefaultWorkdir => SettingsSection::Session,
    }
  }
}

fn settings_text_input(placeholder: impl IntoReactive<SharedString>, field: SettingsTextField) -> TextInput {
  text_input_labeled(placeholder, field.label())
}

/// 设置页下拉的触发器：与文本输入同高同边框，宽度吃满表单列。
pub(super) fn select_trigger(label: impl Fn() -> String + 'static) -> View {
  view()
    .w_full()
    .h(px(CONTROL_MD))
    .px_2()
    .flex_row()
    .items_center()
    .justify_between()
    .gap_2()
    .rounded(radius())
    .border_1()
    .border_color(move || color(zhimaterm_ui::theme::tokens().border_control))
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_input))
    .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_row_hover)))
    .focus_visible(focus_ring)
    .control_motion()
    .child(
      text(label)
        .text_size(text_body())
        .number_of_lines(1)
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
    )
    .child(icon(crate::icons::CHEVRON_DOWN, 10.0).text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)))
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
    .list_class(SELECT_LIST_CLASS)
    .item_class(SELECT_ITEM_CLASS)
    // macOS 的 cover（选中行盖在触发器上）在虚拟列表滚过选中行时会让
    // 整个弹层跳一行；设置页统一固定在触发器下方。
    .cover(false)
    .items(items)
    .value(move || Some(SharedString::from(selected.get().to_string())))
    .open(move || Some(open.get() == Some(kind)))
    .on_open_change(move |event: &SelectEvent| {
      if let SelectEvent::OpenChange(next, reason) = event {
        open.set(next.then_some(kind));
        close_app.settings_dropdown_open.set(*next);
        if !*next && matches!(reason, OpenChangeReason::PressOutside) {
          close_app.note_settings_press_outside();
        }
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
      let mut row = text(entry.title.clone())
        .number_of_lines(1)
        .truncate()
        .flex_1()
        .min_w(px(0.0))
        .text_size(text_body());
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
pub(super) fn SettingsModal() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let snapshot = state.settings_snapshot();
  let (ligatures, features) = snapshot.form_ligature_features();
  let section = signal(SettingsSection::Basic);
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
  let trace_log = signal(snapshot.trace_log_or_default());
  let scrollback_dir = zhimaterm_base::config_paths::scrollback_dir().ok();
  let diagnostics_dir = zhimaterm_base::config_paths::diagnostics_dir().ok();
  let ligature_on = signal(ligatures);
  let features_text = signal(features);
  // 校验/应用错误单独装一个信号：不从 state.settings_error 拷贝初值（装载
  // 错误由顶部 banner 读 state 信号展示），也避免在模态体里裸读 state 信号
  // ——那会把整个设置模态挂进 ModalLayer 的外层 region，信号一变表单全重建。
  let error = signal(None::<FormError>);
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
    nav = nav.child(nav_item(
      item.label(),
      move || selected_section(section, item),
      move || {
        section.set(item);
        // 切页时把下拉状态一起收掉，避免回来时旧 open 值让下拉自动展开。
        open_select.set(None);
        nav_item_state.settings_dropdown_open.set(false);
      },
    ));
  }

  let page_state = state.clone();
  let page_terminal_fonts = terminal_fonts.clone();
  let page_ui_fonts = ui_fonts.clone();
  let page_shell_paths = shell_paths.clone();
  let page_editors = editors.clone();
  let page_scrollback_dir = scrollback_dir.clone();
  let page_diagnostics_dir = diagnostics_dir.clone();
  let page = dynamic(move || {
    let state = page_state.clone();
    let terminal_fonts = page_terminal_fonts.clone();
    let ui_fonts = page_ui_fonts.clone();
    let shell_paths = page_shell_paths.clone();
    let editors = page_editors.clone();
    let scrollback_dir = page_scrollback_dir.clone();
    let diagnostics_dir = page_diagnostics_dir.clone();
    match section.get() {
      SettingsSection::Basic => {
        let ui_items: Vec<SelectItem> = std::iter::once(SelectItem::new("0", "系统默认"))
          .chain(
            ui_fonts
              .iter()
              .enumerate()
              .map(|(index, family)| SelectItem::new((index + 1).to_string(), family.clone())),
          )
          .collect();
        view()
          .flex_col()
          .gap_3()
          .child(page_title(
            "基本",
            "界面文字、字号、文件打开方式与排查日志\n应用后立即生效",
          ))
          .children(ui_fonts.is_empty().then(|| banner("未找到系统字体；界面字体暂不可用。", true)))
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
                settings_text_input("13", SettingsTextField::UiFontSize)
                  .value(move || Some(ui_font_size.get().into()))
                  .on_change(move |text: &String| ui_font_size.set(text.to_owned())),
              ))),
          )
          .child(note(
            "界面字号只缩放文字；控件尺寸与间距保持原样（nsh 的 font_scale 口径）。",
          ))
          .child(
            stacked_hint(
              "文本编辑器",
              "点击文件路径时用哪个程序打开\n系统默认 = 交给操作系统；自定义… 填可执行文件绝对路径",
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
                      settings_text_input("自定义编辑器绝对路径", SettingsTextField::CustomEditorPath)
                        .value(move || Some(editor_custom.get().into()))
                        .on_change(move |text: &String| editor_custom.set(text.to_owned())),
                    )
                  },
                )),
            ),
          )
          .child(check_row_hint(
            TRACE_LOG_LABEL,
            trace_log,
            TRACE_LOG_HINT,
          ))
          .child(stacked_hint(
            DIAGNOSTICS_DIR_LABEL,
            DIAGNOSTICS_DIR_HINT,
            match diagnostics_dir.as_ref() {
              Some(dir) => {
                let shown = dir.display().to_string();
                let dir = dir.clone();
                button()
                  .test_id("open-diagnostics-dir")
                  .accessibility_label("打开诊断目录")
                  .focus_visible(focus_ring)
                  .control_motion()
                  .active(|s| s.scale(PRESS_SCALE))
                  .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_row_hover)))
                  .rounded(radius_sm())
                  .p_1()
                  .on_press(move || {
                    let dir = dir.clone();
                    spawn(async move {
                      if let Err(error) = std::fs::create_dir_all(&dir) {
                        log::warn!(target: "zhimaterm_app", "settings.diagnostics_dir_failed error={error}");
                        return;
                      }
                      if let Err(error) = nsh_core::element::open_path(dir).await {
                        log::warn!(target: "zhimaterm_app", "settings.open_diagnostics_dir_failed error={error}");
                      }
                    });
                  })
                  .child(
                    text(shown)
                      .text_size(text_meta())
                      .text_color(move || color(zhimaterm_ui::theme::tokens().accent)),
                  )
                  .into_element()
              }
              None => text("配置目录不可用，诊断日志没有落点")
                .text_size(text_meta())
                .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text))
                .into_element(),
            },
          ))
          .into_element()
      }
      SettingsSection::Terminal => {
        let terminal_items: Vec<SelectItem> = terminal_fonts
          .iter()
          .enumerate()
          .map(|(index, family)| SelectItem::new(index.to_string(), family.clone()))
          .collect();
        view()
          .flex_col()
          .gap_3()
          .child(page_title(
            "终端",
            "终端网格的字体、特性与终端行为\n字体与特性应用后立即生效，终端核心只影响新会话",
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
                settings_text_input("13", SettingsTextField::TerminalFontSize)
                  .value(move || Some(font_size.get().into()))
                  .on_change(move |text: &String| font_size.set(text.to_owned())),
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
            settings_text_input("ss01 1, zero 1", SettingsTextField::FontFeatures)
              .value(move || Some(features_text.get().into()))
              .on_change(move |text: &String| features_text.set(text.to_owned())),
          ))
          .child(note("连字与 OpenType 特性会随设置下发到终端网格；特性串格式错误时在本页提示。"))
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
            settings_text_input("10000", SettingsTextField::ScrollingHistory)
              .value(move || Some(scrolling_history.get().into()))
              .on_change(move |text: &String| scrolling_history.set(text.to_owned())),
          ))
          .child(when(cfg!(target_os = "macos"), move || {
            check_row_hint(
              "⌥ 作为 Alt",
              option_as_alt,
              "让 ⌥ 键作为 Alt 修饰键送给终端\n功能开：⌥ 是 Alt，shell 的 meta 快捷键可用\n功能关闭：⌥+字母输入特殊字符，如 ⌥B = ∫",
            )
          }))
          .into_element()
      }
      SettingsSection::Session => {
        let scrollback_control = match scrollback_dir {
          Some(dir) => {
            let shown = dir.display().to_string();
            button()
              .accessibility_label("打开回滚记录目录")
              .focus_visible(focus_ring)
              .control_motion()
              .active(|s| s.scale(PRESS_SCALE))
              .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_row_hover)))
              .rounded(radius_sm())
              .p_1()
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
                  .text_size(text_meta())
                  .text_color(move || color(zhimaterm_ui::theme::tokens().accent)),
              )
              .into_element()
          }
          None => text("配置目录不可用，回滚记录没有落点")
            .text_size(text_meta())
            .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text))
            .into_element(),
        };
        view()
          .flex_col()
          .gap_3()
          .child(page_title(
            "会话",
            "本地 Shell、起始目录与会话内容的恢复\n新会话设置只影响新会话；恢复开关应用后立即生效",
          ))
          .child(stacked(
            "本地 Shell",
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
                    settings_text_input("自定义 Shell 绝对路径", SettingsTextField::CustomShellPath)
                      .value(move || Some(shell_custom.get().into()))
                      .on_change(move |text: &String| shell_custom.set(text.to_owned())),
                  )
                },
              )),
          ))
          .child(stacked_hint(
            "默认工作目录",
            "新会话启动时落在哪个目录\n留空 = home；新会话优先沿用当前会话的目录",
            settings_text_input("留空 = 家目录", SettingsTextField::DefaultWorkdir)
              .value(move || Some(local_workdir.get().into()))
              .on_change(move |text: &String| local_workdir.set(text.to_owned())),
          ))
          .child(when(cfg!(windows), move || {
            check_row_hint(
              "PowerShell 工作目录同步",
              powershell_cwd,
              "让 PowerShell 在 cd 后上报新目录，重启能恢复到那里\n功能开：新开的 PowerShell 会话上报目录，重启可恢复\n功能关闭：沿用启动时的目录，cd 后退出仍回到启动目录",
            )
          }))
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
      SettingsSection::Ai => view()
        .flex_col()
        .gap_3()
        .child(page_title(
          "AI",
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
              "只添加本应用的条目，不改你已有的 hook\nWSL 会话不安装\n「未检测到」表示本机没找到该工具的配置目录或命令，仍可显式安装",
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
                .text_size(text_caption())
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

  // 当前表单 → 可应用的设置值。校验失败返回带所属分类的错误；「应用」按钮
  // 的脏标记与实际应用共用这一处，避免两套出口口径。
  let edited_values: Rc<dyn Fn() -> Result<SettingsValues, FormError>> = {
    let terminal_fonts = terminal_fonts.clone();
    let ui_fonts = ui_fonts.clone();
    let shell_paths = shell_paths.clone();
    let editors = editors.clone();
    Rc::new(move || {
      use settings::RegistryChoice;

      let ui_size = validate_in(
        SettingsTextField::UiFontSize.section(),
        settings::validate_ui_font_size(&ui_font_size.get()),
      )?;
      let ui_family = ui_font
        .get()
        .checked_sub(1)
        .and_then(|index| ui_fonts.get(index))
        .cloned();
      let editor = match RegistryChoice::from_index(editor_choice.get(), editors.len()) {
        RegistryChoice::Default => None,
        RegistryChoice::Candidate(index) => {
          let kind = editors.get(index).ok_or_else(|| {
            FormError::new(
              SettingsTextField::CustomEditorPath.section(),
              "编辑器候选已失效，请重新打开设置",
            )
          })?;
          validate_in(
            SettingsTextField::CustomEditorPath.section(),
            settings::validate_text_editor(kind.id()),
          )?
        }
        RegistryChoice::Custom => validate_in(
          SettingsTextField::CustomEditorPath.section(),
          settings::validate_text_editor(&editor_custom.get()),
        )?,
      };
      let family = terminal_fonts
        .get(terminal_font.get())
        .cloned()
        .ok_or_else(|| FormError::new(SettingsSection::Terminal, "没有可选的等宽字体"))?;
      let size = validate_in(
        SettingsTextField::TerminalFontSize.section(),
        settings::validate_font_size(&font_size.get()),
      )?;
      let _ = validate_in(
        SettingsTextField::FontFeatures.section(),
        settings::validate_font_features(&features_text.get()),
      )?;
      let history = validate_in(
        SettingsTextField::ScrollingHistory.section(),
        settings::validate_scrolling_history(&scrolling_history.get()),
      )?;
      let shell = match RegistryChoice::from_index(shell_choice.get(), shell_paths.len()) {
        RegistryChoice::Default => None,
        RegistryChoice::Candidate(index) => {
          let path = shell_paths.get(index).ok_or_else(|| {
            FormError::new(
              SettingsTextField::CustomShellPath.section(),
              "Shell 候选已失效，请重新打开设置",
            )
          })?;
          validate_in(
            SettingsTextField::CustomShellPath.section(),
            settings::validate_local_shell(path),
          )?
        }
        RegistryChoice::Custom => validate_in(
          SettingsTextField::CustomShellPath.section(),
          settings::validate_local_shell(&shell_custom.get()),
        )?,
      };
      let workdir = validate_in(
        SettingsTextField::DefaultWorkdir.section(),
        settings::validate_local_workdir(&local_workdir.get()),
      )?;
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
        trace_log: trace_log.get(),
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
        apply_state
          .apply_settings(&edited)
          .map_err(|message| FormError::new(section.get(), message))?;
        baseline.set(Some(edited));
        Ok(())
      });
      match result {
        Ok(()) => error.set(None),
        Err(form_error) => {
          // 校验或保存失败都回到对应字段所在页；用户不能只看错误串却停在别页。
          section.set(form_error.section);
          open_select.set(None);
          apply_state.settings_dropdown_open.set(false);
          error.set(Some(form_error));
        }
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
      SettingsSection::Basic => {
        ui_font.set(0);
        ui_font_size.set(reset_defaults.ui_font_size_or_default().to_string());
        editor_choice.set(0);
        editor_custom.set(String::new());
        trace_log.set(reset_defaults.trace_log_or_default());
      }
      SettingsSection::Terminal => {
        terminal_font.set(0);
        font_size.set(reset_defaults.font_size_or_default().to_string());
        ligature_on.set(true);
        features_text.set(String::new());
        terminal_backend.set(reset_defaults.terminal_backend_or_default());
        scrolling_history.set(reset_defaults.scrolling_history_or_default().to_string());
        option_as_alt.set(false);
      }
      SettingsSection::Session => {
        shell_choice.set(0);
        shell_custom.set(String::new());
        local_workdir.set(String::new());
        powershell_cwd.set(reset_defaults.powershell_cwd_integration_or_default());
        restore_scrollback.set(false);
      }
      SettingsSection::Ai => restore_agent.set(true),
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
      move || {
        // 下拉展开时，点遮罩只收下拉（nsh 弹层自己的 press-outside），
        // 不把设置模态一起关掉；同一击可能在按下收下拉、抬起才到遮罩。
        if !state.settings_backdrop_closes() {
          return;
        }
        state.modal.set(Modal::None);
      }
    },
    view()
      .test_id("settings-card")
      .w(px(760.0))
      .max_w(Percentage(92.0))
      .h(px(620.0))
      .max_h(Percentage(90.0))
      .flex_col()
      .rounded(radius_lg())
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
              .text_size(text_title())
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
                  Some(error) => error_text(error.message).into_element(),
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
            Some(error) => error_text(error.message).into_element(),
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
        .text_size(text_title())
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
      button()
        .flex_1()
        .h(px(ROW_TALL))
        .flex_row()
        .items_center()
        .justify_center()
        .gap_2()
        .rounded(radius_lg())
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
        .selected(is_selected)
        .accessibility_label(backend.display_name())
        .focus_visible(focus_ring)
        .control_motion()
        .active(|s| s.scale(PRESS_SCALE))
        .on_press(move || selected.set(backend))
        .child(icon(markup, 20.0))
        .child(text(backend.display_name()).text_size(text_meta()).text_color(move || {
          color(if is_selected() {
            zhimaterm_ui::theme::tokens().fg
          } else {
            zhimaterm_ui::theme::tokens().fg_secondary
          })
        }))
        .into_element()
    }))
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
    .p_2()
    .rounded(radius())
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
                .text_size(text_meta())
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
            )
            .child(
              text(if detected { "已检测" } else { "未检测到" })
                .text_size(text_caption())
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            ),
        )
        .child(
          text(state_text)
            .text_size(text_caption())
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
            .text_size(text_caption())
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

#[cfg(test)]
mod tests {
  use super::{
    DIAGNOSTICS_DIR_HINT, DIAGNOSTICS_DIR_LABEL, SettingsSection, SettingsTextField, TRACE_LOG_HINT, TRACE_LOG_LABEL,
    validate_in,
  };

  #[test]
  fn settings_sections_match_adr_071() {
    assert_eq!(
      SettingsSection::ALL.map(SettingsSection::label),
      ["基本", "终端", "会话", "AI"]
    );
    assert_eq!(
      SettingsTextField::ALL.map(SettingsTextField::section),
      [
        SettingsSection::Basic,
        SettingsSection::Terminal,
        SettingsSection::Terminal,
        SettingsSection::Terminal,
        SettingsSection::Basic,
        SettingsSection::Session,
        SettingsSection::Session,
      ]
    );
  }

  #[test]
  fn basic_page_exposes_trace_log_and_diagnostics_dir() {
    assert_eq!(TRACE_LOG_LABEL, "排查日志");
    assert_eq!(DIAGNOSTICS_DIR_LABEL, "诊断目录");
    let trace_lines: Vec<_> = TRACE_LOG_HINT.lines().collect();
    assert_eq!(trace_lines.len(), 3, "开关说明按现有三行口径");
    assert!(trace_lines[1].starts_with("功能开："));
    assert!(trace_lines[2].starts_with("功能关闭："));
    assert!(DIAGNOSTICS_DIR_HINT.contains("点击路径"));
  }

  #[test]
  fn validation_errors_carry_the_owning_section() {
    let error = validate_in(SettingsSection::Terminal, Err::<(), _>("invalid history".to_owned())).unwrap_err();
    assert_eq!(error.section, SettingsSection::Terminal);
    assert_eq!(error.message, "invalid history");
  }

  #[test]
  fn settings_text_inputs_use_their_real_field_names() {
    assert_eq!(
      SettingsTextField::ALL.map(SettingsTextField::label),
      [
        "界面字号",
        "终端字号",
        "字体特性",
        "滚动历史行数",
        "自定义编辑器路径",
        "自定义 Shell 路径",
        "默认工作目录",
      ]
    );
  }
}
