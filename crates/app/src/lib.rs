//! ZhimaTerm 的 nsh 应用根（ADR-072）。
//!
//! UI 框架依赖只在本 crate 与 `zhimaterm-ui`：领域 crate（base/terminal/
//! local/session/connections/recording）不依赖 nsh。依赖方向：
//! `app -> ui -> nsh + base`，`app -> 全部领域 crate`。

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
mod ui_theme;
mod workspace;

use std::rc::Rc;

use nsh_core::{
  desktop::MenuRole,
  element::desktop::{MenuItem, set_application_menu, window as app_window},
  prelude::*,
};
use zhimaterm_base::input::platform_keystroke;

use crate::state::{AppState, ConnectView, Modal, SidebarSegment};
use crate::workspace::SplitAxis;
use zhimaterm_ui::widgets::color;

/// nsh 的键位串用 `+` 连接修饰键；`zhimaterm-base` 的声明与显示用 `-`。
fn key(mac: &'static str, other: &'static str) -> String {
  platform_keystroke(mac, other).replace('-', "+")
}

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

fn bind_shortcuts(state: &Rc<AppState>) {
  fn bind(state: &Rc<AppState>, mac: &'static str, other: &'static str, action: impl Fn(&Rc<AppState>) + 'static) {
    let state = state.clone();
    on_key(&key(mac, other), move |_| {
      if state.modal.get().is_none() {
        action(&state);
      }
    });
  }

  bind(state, "cmd-t", "ctrl-shift-t", |state| state.open_local());
  bind(state, "cmd-w", "ctrl-shift-w", |state| close_focused(state));
  bind(state, "cmd-,", "ctrl-,", |state| state.open_settings());
  bind(state, "cmd-shift-e", "ctrl-shift-e", |state| {
    // ADR-061 §1：切回会话段并把焦点交给会话列表，↑↓ 即可键盘浏览。
    state.focus_session_list();
  });
  bind(state, "cmd-shift-m", "ctrl-shift-m", |state| {
    state.set_sidebar(SidebarSegment::Run);
  });
  bind(state, "cmd-shift-s", "ctrl-shift-s", toggle_sftp);
  bind(state, "cmd-shift-]", "ctrl-tab", |state| state.cycle(1));
  bind(state, "cmd-shift-[", "ctrl-shift-tab", |state| state.cycle(-1));
  bind(state, "cmd-f", "ctrl-shift-f", |state| toggle_search(state));
  bind(state, "cmd-alt-left", "ctrl-alt-left", |state| {
    if !state.search_open.get() {
      state.cycle_pane(-1);
    }
  });
  bind(state, "cmd-alt-right", "ctrl-alt-right", |state| {
    if !state.search_open.get() {
      state.cycle_pane(1);
    }
  });
  bind(state, "cmd-d", "ctrl-shift-d", |state| {
    state.split(SplitAxis::SideBySide);
  });
  bind(state, "cmd-shift-d", "ctrl-shift-alt-d", |state| {
    state.split(SplitAxis::Stacked);
  });

  let escape = state.clone();
  on_key_with(
    "escape",
    nsh_core::element::KeyOptions {
      when: nsh_core::keymap::When::Always,
      over_focused: nsh_core::keymap::OverFocused::Always,
      ..Default::default()
    },
    move |_| match escape.modal.get() {
      Modal::Connect => {
        if escape.connect_view.get() == ConnectView::Edit {
          escape.connect_view.set(ConnectView::List);
        } else {
          escape.modal.set(Modal::None);
        }
      }
      Modal::None => {
        if escape.search_open.get() {
          escape.close_search();
        }
      }
      _ => escape.cancel_modal(),
    },
  );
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

fn toggle_sftp(state: &Rc<AppState>) {
  let leaving = state.sidebar.get() == SidebarSegment::Sftp;
  let next = if leaving {
    SidebarSegment::Sessions
  } else {
    SidebarSegment::Sftp
  };
  state.set_sidebar(next);
  // 离开 SFTP 段把焦点还给终端；进段由 set_sidebar 聚焦文件列表。
  if leaving {
    state.focus_active_terminal();
  }
}

/// 桌面应用菜单：设置、会话、视图与窗口命令都从同一份状态生成，
/// 快捷键与 `keymap` 绑定调用同一个函数（设计指南「桌面应用提供完整的
/// 应用菜单」）。
fn bind_application_menu(state: &Rc<AppState>) {
  /// 模态打开时应用级命令不启动，与 `bind_shortcuts` 的守卫一致。
  fn on_active(state: Rc<AppState>, action: impl Fn(&Rc<AppState>) + 'static) -> impl Fn() {
    move || {
      if state.modal.get().is_none() {
        action(&state);
      }
    }
  }

  let menu_state = state.clone();
  effect(move || {
    // 分屏增删只 bump layout_rev，菜单的多分屏可用状态要跟着重建。
    let _ = menu_state.layout_rev.get();
    let has_tab = menu_state.active.get().is_some();
    let multi_pane = menu_state
      .active_tab()
      .is_some_and(|tab| tab.tree.borrow().panes().len() > 1);
    let modal_open = !menu_state.modal.get().is_none();
    let can_act = !modal_open;
    let segment = menu_state.sidebar.get();
    let app_menu = MenuItem::submenu(
      "ZhimaTerm",
      [
        MenuItem::role(MenuRole::About).label("关于 ZhimaTerm"),
        MenuItem::separator(),
        MenuItem::new("设置…")
          .shortcut("mod+,")
          .disabled(!can_act)
          .on_select(on_active(menu_state.clone(), |state| state.open_settings())),
        MenuItem::new("主题…")
          .disabled(!can_act)
          .on_select(on_active(menu_state.clone(), |state| state.modal.set(Modal::Theme))),
        MenuItem::separator(),
        MenuItem::role(MenuRole::Hide).label("隐藏 ZhimaTerm"),
        MenuItem::role(MenuRole::HideOthers).label("隐藏其他"),
        MenuItem::role(MenuRole::ShowAll).label("全部显示"),
        MenuItem::separator(),
        MenuItem::role(MenuRole::Quit).label("退出 ZhimaTerm"),
      ],
    );
    let file_menu = MenuItem::submenu(
      "文件",
      [
        MenuItem::new("新建本地会话")
          .shortcut("mod+t")
          .disabled(!can_act)
          .on_select(on_active(menu_state.clone(), |state| state.open_local())),
        MenuItem::new("新建 SSH 会话…")
          .disabled(!can_act)
          .on_select(on_active(menu_state.clone(), |state| state.open_connect())),
        MenuItem::separator(),
        MenuItem::new("关闭会话")
          .shortcut("mod+w")
          .disabled(!can_act || !has_tab)
          .on_select(on_active(menu_state.clone(), |state| close_focused(state))),
      ],
    );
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
    let view_menu = MenuItem::submenu(
      "显示",
      [
        MenuItem::new("会话列表")
          .shortcut("mod+shift+e")
          .checked(segment == SidebarSegment::Sessions)
          .disabled(!can_act)
          .on_select(on_active(menu_state.clone(), |state| state.focus_session_list())),
        MenuItem::new("SFTP")
          .shortcut("mod+shift+s")
          .checked(segment == SidebarSegment::Sftp)
          .disabled(!can_act)
          .on_select(on_active(menu_state.clone(), toggle_sftp)),
        MenuItem::new("运行信息")
          .shortcut("mod+shift+m")
          .checked(segment == SidebarSegment::Run)
          .disabled(!can_act)
          .on_select(on_active(menu_state.clone(), |state| {
            state.set_sidebar(SidebarSegment::Run)
          })),
        MenuItem::separator(),
        MenuItem::new("下一个会话")
          .shortcut("mod+shift+]")
          .disabled(!can_act || !has_tab)
          .on_select(on_active(menu_state.clone(), |state| state.cycle(1))),
        MenuItem::new("上一个会话")
          .shortcut("mod+shift+[")
          .disabled(!can_act || !has_tab)
          .on_select(on_active(menu_state.clone(), |state| state.cycle(-1))),
        MenuItem::separator(),
        MenuItem::new("搜索")
          .shortcut("mod+f")
          .disabled(!can_act)
          .on_select(on_active(menu_state.clone(), |state| toggle_search(state))),
        MenuItem::separator(),
        MenuItem::new("向右分屏")
          .shortcut("mod+d")
          .disabled(!can_act || !has_tab)
          .on_select(on_active(menu_state.clone(), |state| {
            state.split(SplitAxis::SideBySide)
          })),
        MenuItem::new("向下分屏")
          .shortcut("mod+shift+d")
          .disabled(!can_act || !has_tab)
          .on_select(on_active(menu_state.clone(), |state| state.split(SplitAxis::Stacked))),
        MenuItem::new("上一个分屏")
          .shortcut("mod+alt+left")
          .disabled(!can_act || !multi_pane)
          .on_select(on_active(menu_state.clone(), |state| state.cycle_pane(-1))),
        MenuItem::new("下一个分屏")
          .shortcut("mod+alt+right")
          .disabled(!can_act || !multi_pane)
          .on_select(on_active(menu_state.clone(), |state| state.cycle_pane(1))),
        MenuItem::separator(),
        MenuItem::role(MenuRole::ToggleFullScreen).label("切换全屏"),
      ],
    );
    let window_menu = MenuItem::submenu(
      "窗口",
      [
        MenuItem::role(MenuRole::Minimize).label("最小化"),
        MenuItem::role(MenuRole::Zoom).label("缩放"),
        MenuItem::separator(),
        MenuItem::role(MenuRole::Close).label("关闭窗口"),
      ],
    );
    let help_menu = MenuItem::submenu(
      "帮助",
      [MenuItem::new("键盘快捷键…")
        .disabled(!can_act)
        .on_select(on_active(menu_state.clone(), |state| state.modal.set(Modal::Shortcuts)))],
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
