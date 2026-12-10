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

use nsh_core::{element::desktop::window as app_window, prelude::*};
use zhimaterm_base::input::platform_keystroke;

/// nsh 的键位串用 `+` 连接修饰键；`zhimaterm-base` 的声明与显示用 `-`。
fn key(mac: &'static str, other: &'static str) -> String {
  platform_keystroke(mac, other).replace('-', "+")
}

use crate::state::{AppState, ConnectView, Modal};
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
  let quit_state = state.clone();
  nsh_core::element::desktop::on_quit_request(move || quit_state.save_workspace());
  // 右键菜单与模态/拖拽互斥（ADR-074 §3）：任一出现即收菜单，渲染层不用
  // 再各自判断。
  let menu_state = state.clone();
  effect(move || {
    if !menu_state.modal.get().is_none() || menu_state.tab_drag.get().is_some() {
      menu_state.sidebar_menu.set(None);
    }
  });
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
  bind(state, "cmd-w", "ctrl-shift-w", |state| {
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
  });
  bind(state, "cmd-,", "ctrl-,", |state| state.open_settings());
  bind(state, "cmd-shift-e", "ctrl-shift-e", |state| {
    // ADR-061 §1：切回会话段并把焦点交给会话列表，↑↓ 即可键盘浏览。
    state.focus_session_list();
  });
  bind(state, "cmd-shift-m", "ctrl-shift-m", |state| {
    state.set_sidebar(crate::state::SidebarSegment::Run);
  });
  bind(state, "cmd-shift-s", "ctrl-shift-s", |state| {
    let leaving = state.sidebar.get() == crate::state::SidebarSegment::Sftp;
    let next = if leaving {
      crate::state::SidebarSegment::Sessions
    } else {
      crate::state::SidebarSegment::Sftp
    };
    state.set_sidebar(next);
    // 离开 SFTP 段把焦点还给终端；进段由 set_sidebar 聚焦文件列表。
    if leaving {
      state.focus_active_terminal();
    }
  });
  bind(state, "cmd-shift-]", "ctrl-tab", |state| state.cycle(1));
  bind(state, "cmd-shift-[", "ctrl-shift-tab", |state| state.cycle(-1));
  bind(state, "cmd-f", "ctrl-shift-f", |state| {
    state.search_open.update(|open| *open = !*open);
    if !state.search_open.get() {
      state.close_search();
    }
  });
  bind(state, "cmd-d", "ctrl-shift-d", |state| {
    state.split(crate::workspace::SplitAxis::SideBySide);
  });
  bind(state, "cmd-shift-d", "ctrl-shift-alt-d", |state| {
    state.split(crate::workspace::SplitAxis::Stacked);
  });

  let escape = state.clone();
  on_key_with(
    "escape",
    nsh_core::element::KeyOptions {
      when: nsh_core::keymap::When::Always,
      over_focused: nsh_core::keymap::OverFocused::Always,
      ..Default::default()
    },
    move |_| {
      // 右键锚定菜单在场时 Esc 只收菜单（ADR-074 §3）。
      if escape.sidebar_menu.get().is_some() {
        escape.sidebar_menu.set(None);
        return;
      }
      match escape.modal.get() {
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
      }
    },
  );
}
