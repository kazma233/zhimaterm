//! ZhimaTerm 的 nsh 应用根（ADR-072）。
//!
//! UI 框架依赖只在本 crate 与 `zhimaterm-ui`：领域 crate（base/terminal/
//! local/session）不依赖 nsh。依赖方向：
//! `app -> ui -> nsh + base`，`app -> 全部领域 crate`。

mod editor;
mod icons;
mod modals;
mod panes;
mod settings;
mod shell;
mod sidebar;
mod state;
mod terminal;
mod terminal_geometry;
mod terminal_input;
mod title_bar;
mod trace;
mod ui_theme;
mod workspace;

use std::rc::Rc;

#[cfg(any(target_os = "macos", test))]
use nsh_core::desktop::MenuRole;
#[cfg(target_os = "macos")]
use nsh_core::element::desktop::{MenuItem, current_window, set_application_menu};
use nsh_core::{element::desktop::window as app_window, prelude::*};
use zhimaterm_base::input::{AppAction, BindingSurface, SHORTCUTS, Shortcut};

use crate::state::{AppState, Modal};
use crate::workspace::SplitAxis;
use zhimaterm_ui::widgets::color;

/// 本 crate 的 UI set：TSX 入口可以导入 `App`（Rust 根仍是同一个组件）。
#[native_module("zhimaterm/native")]
fn native(registry: &mut Registry) {
  registry.register::<App>();
}

/// 应用根：建立外壳状态、声明主窗口并绑定应用级快捷键。
#[component]
pub fn App() -> impl IntoElement {
  let state = AppState::new();
  provide_context(state.clone());
  bind_shortcuts(&state);
  #[cfg(target_os = "macos")]
  bind_application_menu(&state);
  let quit_state = state.clone();
  nsh_core::element::desktop::on_quit_request(move || quit_state.save_workspace());
  app_window().id("main").content(shell_root)
}

fn shell_root() -> AnyElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  view()
    .flex_1()
    .flex_col()
    // nsh 的 host token 会覆盖主题里的 font-sans；界面字体在根视图显式设置，
    // 所有未单独指定字体的文字都继承它。
    .font_family(move || {
      state
        .ui_font_family
        .get()
        .map(SharedString::from)
        .unwrap_or_else(|| SharedString::from("system-ui"))
    })
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_root))
    .child(crate::shell::shell())
    .into_element()
}

fn root_shortcuts() -> impl Iterator<Item = &'static Shortcut> {
  SHORTCUTS
    .iter()
    .filter(|shortcut| shortcut.binding == BindingSurface::AppRoot)
}

fn bind_shortcuts(state: &Rc<AppState>) {
  for shortcut in root_shortcuts() {
    let state = state.clone();
    let action = shortcut.action;
    let keystroke = shortcut.binding();
    on_key_with(
      &keystroke,
      nsh_core::element::KeyOptions {
        when: nsh_core::keymap::When::Always,
        over_focused: nsh_core::keymap::OverFocused::Always,
        ..Default::default()
      },
      move |_| {
        if state.action_available(action) {
          run_action(&state, action);
        }
      },
    );
  }

  let escape = state.clone();
  on_key_with(
    "escape",
    nsh_core::element::KeyOptions {
      when: nsh_core::keymap::When::Always,
      over_focused: nsh_core::keymap::OverFocused::Always,
      ..Default::default()
    },
    move |_| {
      if escape.context_menu_tab.get().is_some() {
        escape.close_context_menu();
        return;
      }
      match escape.modal.get() {
        Modal::None => {
          if escape.search_open.get() {
            escape.close_search();
          }
        }
        _ => escape.cancel_modal(),
      }
    },
  );
}

/// 快捷键与 macOS 应用菜单共用的唯一动作分派。新增表项时由编译器
/// 强制在这里给出实现，避免菜单和 keymap 各自写闭包后漂移。
fn run_action(state: &AppState, action: AppAction) {
  let _span = crate::trace::span!("run_action", action);
  match action {
    AppAction::NewLocalSession => state.open_local(),
    AppAction::CloseSession => close_focused(state),
    AppAction::OpenSettings => state.open_settings(),
    AppAction::FocusSessionList => {
      // ADR-061 §1：把焦点交给常驻会话列表，↑↓ 即可键盘浏览。
      state.focus_session_list();
    }
    AppAction::ToggleRunPanel => state.toggle_run_panel(),
    AppAction::NextSession => state.cycle(1),
    AppAction::PreviousSession => state.cycle(-1),
    AppAction::CopySelection => {
      if let Some(entry) = state.active_entry()
        && !entry.copy_selection()
      {
        log::warn!(target: "zhimaterm_app", "terminal.copy_rejected");
      }
    }
    AppAction::Paste => paste_focused_terminal(state),
    AppAction::Search => toggle_search(state),
    AppAction::FocusPreviousPane => {
      if !state.search_open.get() {
        state.cycle_pane(-1);
      }
    }
    AppAction::FocusNextPane => {
      if !state.search_open.get() {
        state.cycle_pane(1);
      }
    }
    AppAction::SplitRight => state.split(SplitAxis::SideBySide),
    AppAction::SplitDown => state.split(SplitAxis::Stacked),
    AppAction::ZoomIn => state.zoom_focused_font(1),
    AppAction::ZoomOut => state.zoom_focused_font(-1),
    AppAction::ResetZoom => state.reset_focused_font(),
    AppAction::PreviousPrompt => {
      state.jump_focused_mark(zhimaterm_terminal::MarkDirection::Previous);
    }
    AppAction::NextPrompt => {
      state.jump_focused_mark(zhimaterm_terminal::MarkDirection::Next);
    }
  }
}

/// 终端剪贴板快捷键目前由终端视图持有焦点时注册；这里保留同一动作的
/// 业务实现，供后续菜单或统一路由复用，不另行发明第二套终端语义。
fn paste_focused_terminal(state: &AppState) {
  let Some(entry) = state.active_entry() else {
    return;
  };
  let Some(id) = entry.begin_paste() else {
    return;
  };
  let complete = entry.clone();
  crate::terminal::paste_from_clipboard(move |text| complete.complete_paste(id, text));
}

/// 关闭聚焦格：需要确认时走确认模态，否则直接关。
fn close_focused(state: &AppState) {
  let Some(tab) = state.active_tab() else {
    return;
  };
  let pane = tab.focused_pane();
  if tab.needs_confirmation(Some(pane)) {
    state.modal.set(Modal::ConfirmClose {
      tab: tab.id,
      pane: Some(pane),
    });
  } else {
    state.close_focused_pane();
  }
}

fn toggle_search(state: &AppState) {
  state.search_open.update(|open| *open = !*open);
  if !state.search_open.get() {
    state.close_search();
  }
}

/// macOS 菜单里带快捷键的自定义项。菜单本身不保存键位或动作闭包，构建时
/// 按 action 回查 [`SHORTCUTS`]，菜单选择和 keymap 都落到 [`run_action`]。
#[cfg(any(target_os = "macos", test))]
const APP_MENU_ACTIONS: &[AppAction] = &[AppAction::OpenSettings];

#[cfg(any(target_os = "macos", test))]
const FILE_MENU_SECTIONS: &[&[AppAction]] = &[&[AppAction::NewLocalSession], &[AppAction::CloseSession]];

#[cfg(any(target_os = "macos", test))]
const VIEW_MENU_SECTIONS: &[&[AppAction]] = &[
  &[AppAction::FocusSessionList],
  &[AppAction::NextSession, AppAction::PreviousSession],
  &[AppAction::Search],
  &[
    AppAction::SplitRight,
    AppAction::SplitDown,
    AppAction::FocusPreviousPane,
    AppAction::FocusNextPane,
  ],
  &[AppAction::ZoomIn, AppAction::ZoomOut, AppAction::ResetZoom],
  &[AppAction::PreviousPrompt, AppAction::NextPrompt],
];

/// 窗口菜单是系统 role 与普通项的混合：关闭窗口不能使用
/// `MenuRole::Close`，该 role 会自动带 Cmd+W，与 `CloseSession` 同键
/// （NSH-12 要求键位唯一）。这份声明同时供 macOS 构建与跨平台测试使用。
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowMenuEntry {
  Minimize,
  Zoom,
  Separator,
  CloseWindow,
}

#[cfg(any(target_os = "macos", test))]
const WINDOW_MENU_ENTRIES: &[WindowMenuEntry] = &[
  WindowMenuEntry::Minimize,
  WindowMenuEntry::Zoom,
  WindowMenuEntry::Separator,
  WindowMenuEntry::CloseWindow,
];

#[cfg(any(target_os = "macos", test))]
impl WindowMenuEntry {
  #[cfg(target_os = "macos")]
  fn label(self) -> &'static str {
    match self {
      WindowMenuEntry::Minimize => "最小化",
      WindowMenuEntry::Zoom => "缩放",
      WindowMenuEntry::Separator | WindowMenuEntry::CloseWindow => {
        panic!("only role items have labels")
      }
    }
  }

  fn menu_role(self) -> Option<MenuRole> {
    match self {
      WindowMenuEntry::Minimize => Some(MenuRole::Minimize),
      WindowMenuEntry::Zoom => Some(MenuRole::Zoom),
      WindowMenuEntry::Separator | WindowMenuEntry::CloseWindow => None,
    }
  }
}

#[cfg(target_os = "macos")]
fn window_menu_items() -> Vec<MenuItem> {
  WINDOW_MENU_ENTRIES
    .iter()
    .map(|&entry| match entry {
      WindowMenuEntry::Separator => MenuItem::separator(),
      WindowMenuEntry::CloseWindow => MenuItem::new("关闭窗口").on_select(|| current_window().close()),
      entry => MenuItem::role(entry.menu_role().expect("non-close window entries are roles")).label(entry.label()),
    })
    .collect()
}

#[cfg(any(target_os = "macos", test))]
fn menu_shortcut(action: AppAction) -> Option<&'static Shortcut> {
  SHORTCUTS
    .iter()
    .find(|shortcut| shortcut.action == action && shortcut.menu_label.is_some())
}

/// 菜单项的可用状态与 keymap 无关，只描述当前工作区能不能执行该动作。
#[cfg(target_os = "macos")]
fn menu_action_enabled(action: AppAction, can_act: bool, has_tab: bool, multi_pane: bool) -> bool {
  if !can_act {
    return false;
  }
  match action {
    AppAction::NewLocalSession | AppAction::OpenSettings | AppAction::FocusSessionList | AppAction::Search => true,
    AppAction::CloseSession
    | AppAction::NextSession
    | AppAction::PreviousSession
    | AppAction::SplitRight
    | AppAction::SplitDown
    | AppAction::ZoomIn
    | AppAction::ZoomOut
    | AppAction::ResetZoom
    | AppAction::PreviousPrompt
    | AppAction::NextPrompt => has_tab,
    AppAction::FocusPreviousPane | AppAction::FocusNextPane => has_tab && multi_pane,
    // ADR-080：运行面板没有菜单项；复制/粘贴由 Edit 的系统 role 承担。
    AppAction::ToggleRunPanel | AppAction::CopySelection | AppAction::Paste => false,
  }
}

#[cfg(target_os = "macos")]
fn on_active(state: Rc<AppState>, action: AppAction) -> impl Fn() {
  move || {
    if state.modal.get().is_none() {
      run_action(&state, action);
    }
  }
}

#[cfg(target_os = "macos")]
fn shortcut_menu_items(
  state: &Rc<AppState>,
  actions: &[AppAction],
  can_act: bool,
  has_tab: bool,
  multi_pane: bool,
) -> Vec<MenuItem> {
  actions
    .iter()
    .map(|&action| {
      let shortcut = menu_shortcut(action)
        .unwrap_or_else(|| panic!("{action:?} is declared in the application menu but not SHORTCUTS"));
      let label = shortcut
        .menu_label
        .unwrap_or_else(|| panic!("{action:?} has no application menu label"));
      MenuItem::new(label)
        .shortcut(&shortcut.binding())
        .disabled(!menu_action_enabled(action, can_act, has_tab, multi_pane))
        .on_select(on_active(state.clone(), action))
    })
    .collect()
}

/// macOS 应用菜单：带快捷键的项全部由 `SHORTCUTS + run_action` 生成。
/// Windows/Linux 没有系统菜单栏，不注册这些 `mod` accelerator（ADR-072）。
#[cfg(target_os = "macos")]
fn bind_application_menu(state: &Rc<AppState>) {
  let menu_state = state.clone();
  effect(move || {
    // 分屏增删只 bump layout_rev，菜单的多分屏可用状态要跟着重建。
    let _ = menu_state.layout_rev.get();
    let has_tab = menu_state.active.get().is_some();
    let multi_pane = menu_state
      .active_tab()
      .is_some_and(|tab| tab.tree.borrow().panes().len() > 1);
    let can_act = menu_state.modal.get().is_none();

    let mut app_items = vec![
      MenuItem::role(MenuRole::About).label("关于 ZhimaTerm"),
      MenuItem::separator(),
    ];
    app_items.extend(shortcut_menu_items(
      &menu_state,
      APP_MENU_ACTIONS,
      can_act,
      has_tab,
      multi_pane,
    ));
    let theme_state = menu_state.clone();
    app_items.push(MenuItem::new("主题…").disabled(!can_act).on_select(move || {
      if theme_state.modal.get().is_none() {
        theme_state.modal.set(Modal::Theme);
      }
    }));
    app_items.extend([
      MenuItem::separator(),
      MenuItem::role(MenuRole::Hide).label("隐藏 ZhimaTerm"),
      MenuItem::role(MenuRole::HideOthers).label("隐藏其他"),
      MenuItem::role(MenuRole::ShowAll).label("全部显示"),
      MenuItem::separator(),
      MenuItem::role(MenuRole::Quit).label("退出 ZhimaTerm"),
    ]);
    let app_menu = MenuItem::submenu("ZhimaTerm", app_items);

    let mut file_items = Vec::new();
    for (index, actions) in FILE_MENU_SECTIONS.iter().enumerate() {
      if index > 0 {
        file_items.push(MenuItem::separator());
      }
      file_items.extend(shortcut_menu_items(&menu_state, actions, can_act, has_tab, multi_pane));
    }
    let file_menu = MenuItem::submenu("文件", file_items);

    let edit_menu = MenuItem::submenu(
      "编辑",
      [
        MenuItem::role(MenuRole::Undo).label("撤销"),
        MenuItem::role(MenuRole::Redo).label("重做"),
        MenuItem::separator(),
        MenuItem::role(MenuRole::Cut).label("剪切"),
        MenuItem::role(MenuRole::Copy).label("拷贝"),
        MenuItem::role(MenuRole::Paste).label("粘贴"),
        MenuItem::role(MenuRole::SelectAll).label("全选"),
      ],
    );

    let mut view_items = Vec::new();
    for (index, actions) in VIEW_MENU_SECTIONS.iter().enumerate() {
      if index > 0 {
        view_items.push(MenuItem::separator());
      }
      view_items.extend(shortcut_menu_items(&menu_state, actions, can_act, has_tab, multi_pane));
    }
    view_items.push(MenuItem::separator());
    view_items.push(MenuItem::role(MenuRole::ToggleFullScreen).label("切换全屏"));
    let view_menu = MenuItem::submenu("显示", view_items);

    let window_menu = MenuItem::submenu("窗口", window_menu_items());

    let help_state = menu_state.clone();
    let help_menu = MenuItem::submenu(
      "帮助",
      [MenuItem::new("键盘快捷键…").disabled(!can_act).on_select(move || {
        if help_state.modal.get().is_none() {
          help_state.modal.set(Modal::Shortcuts);
        }
      })],
    );

    set_application_menu(Some(vec![
      app_menu,
      file_menu,
      edit_menu,
      view_menu,
      window_menu,
      help_menu,
    ]));
  });
}

#[cfg(test)]
mod tests {
  use std::collections::HashSet;

  use super::{
    APP_MENU_ACTIONS, FILE_MENU_SECTIONS, VIEW_MENU_SECTIONS, WINDOW_MENU_ENTRIES, WindowMenuEntry, menu_shortcut,
    root_shortcuts,
  };
  use zhimaterm_base::input::{AppAction, BindingSurface, SHORTCUTS, binding_keystroke};

  fn declared_menu_actions() -> HashSet<AppAction> {
    APP_MENU_ACTIONS
      .iter()
      .copied()
      .chain(FILE_MENU_SECTIONS.iter().flat_map(|section| section.iter().copied()))
      .chain(VIEW_MENU_SECTIONS.iter().flat_map(|section| section.iter().copied()))
      .collect()
  }

  #[test]
  fn menu_actions_have_one_table_row_and_one_root_binding() {
    let declared = declared_menu_actions();
    assert_eq!(
      declared.len(),
      APP_MENU_ACTIONS.len()
        + FILE_MENU_SECTIONS.iter().map(|section| section.len()).sum::<usize>()
        + VIEW_MENU_SECTIONS.iter().map(|section| section.len()).sum::<usize>(),
      "a menu action must not be declared twice"
    );

    for &action in &declared {
      let rows: Vec<_> = SHORTCUTS.iter().filter(|shortcut| shortcut.action == action).collect();
      assert_eq!(rows.len(), 1, "{action:?} must have exactly one shortcut row");
      let row = rows[0];
      assert_eq!(
        row.binding,
        BindingSurface::AppRoot,
        "{action:?} must be bound by the app root"
      );
      assert!(row.menu_label.is_some(), "{action:?} must be menu-discoverable");
      assert_eq!(menu_shortcut(action).map(|shortcut| shortcut.action), Some(action));
      assert_eq!(row.binding(), binding_keystroke(row.mac, row.other));
      assert_eq!(
        root_shortcuts().filter(|shortcut| shortcut.action == action).count(),
        1,
        "{action:?} must have exactly one keymap binding"
      );
    }

    let table_menu_actions: HashSet<_> = SHORTCUTS
      .iter()
      .filter(|shortcut| shortcut.menu_label.is_some())
      .map(|shortcut| shortcut.action)
      .collect();
    assert_eq!(
      declared, table_menu_actions,
      "the declared macOS menu and the reference table must expose the same actions"
    );
  }

  #[test]
  fn ctrl_slash_run_panel_is_the_explicit_menu_exception() {
    let row = SHORTCUTS
      .iter()
      .find(|shortcut| shortcut.action == AppAction::ToggleRunPanel)
      .expect("Ctrl+/ toggle is in the table");
    assert_eq!(row.mac, "ctrl-/");
    assert_eq!(row.other, "ctrl-/");
    assert_eq!(
      row.display.current(),
      if cfg!(target_os = "macos") { "⌃/" } else { "Ctrl+/" }
    );
    assert_eq!(row.binding, BindingSurface::AppRoot);
    assert!(
      row.menu_label.is_none(),
      "ADR-080: Ctrl+/ must not add an application menu item"
    );
    assert!(menu_shortcut(AppAction::ToggleRunPanel).is_none());
    assert!(!declared_menu_actions().contains(&AppAction::ToggleRunPanel));
    let root_shortcuts_without_menu: Vec<_> = root_shortcuts()
      .filter(|shortcut| shortcut.menu_label.is_none())
      .map(|shortcut| shortcut.action)
      .collect();
    assert_eq!(
      root_shortcuts_without_menu,
      vec![AppAction::ToggleRunPanel],
      "Ctrl+/ is the only root-bound shortcut intentionally omitted from the application menu"
    );
  }

  #[test]
  fn window_close_does_not_share_the_close_session_shortcut() {
    use nsh_core::desktop::{MenuRole, Shortcut};

    let close_session = menu_shortcut(AppAction::CloseSession).expect("CloseSession must be declared in the File menu");
    assert_eq!(close_session.mac, "cmd-w");
    let close_session = Shortcut::parse("cmd+w", true).expect("cmd+w parses");
    assert_eq!(
      MenuRole::Close.shortcut(true),
      Some(close_session),
      "MenuRole::Close would duplicate CloseSession's shortcut"
    );

    assert!(WINDOW_MENU_ENTRIES.contains(&WindowMenuEntry::CloseWindow));
    assert_eq!(WindowMenuEntry::CloseWindow.menu_role(), None);
    assert!(
      !WINDOW_MENU_ENTRIES
        .iter()
        .any(|entry| entry.menu_role() == Some(MenuRole::Close)),
      "关闭窗口必须保持普通 MenuItem，不能由 MenuRole::Close 自动占用 Cmd+W"
    );
  }
}
