//! 窗口外壳：顶栏、侧栏、终端区、搜索条、主题浮层与模态层。
//!
//! 视图只装配，不持有业务状态；分屏拓扑来自 `Tab` 的 `PaneTree`，面板
//! 拖动与尺寸归 nsh 的 `h_resizable` / `v_resizable`（ADR-072）。

use std::rc::Rc;

use crate::icons;
use crate::state::AppState;
use crate::terminal::terminal_pane;
use crate::title_bar::app_title_bar;
use crate::workspace::{LayoutSpec, SplitAxis};
use nsh_base::{h_resizable, resizable_panel, v_resizable};
use nsh_core::{
  desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes},
  element::desktop::current_window,
  prelude::*,
};
use zhimaterm_ui::scale::ui_text;
use zhimaterm_ui::widgets::{color, floating_card, icon_svg, text_input};

#[component]
pub fn Shell() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let title_state = state.clone();
  effect(move || {
    let _ = title_state.layout_rev.get();
    let _ = title_state.active.get();
    let mut attributes = WindowAttributes::default();
    attributes.title = Some(title_state.window_title());
    let mut bar = TitleBarOptions::default();
    bar.style = TitleBarStyle::Hidden;
    bar.height = Some(px(crate::title_bar::TITLE_BAR_HEIGHT));
    attributes.title_bar = Some(bar);
    current_window().set(attributes);
  });
  // 信任/密码请求按格排队：当前模态关掉后再弹下一个等待中的请求。
  let auth_state = state.clone();
  effect(move || {
    if !auth_state.modal.get().is_none() {
      return;
    }
    for tab in auth_state.tabs.get() {
      for entry in tab.entries.borrow().values() {
        if entry.trust.get().is_some() {
          auth_state.modal.set(crate::state::Modal::Trust(entry.id));
          return;
        }
        if entry.password.get().is_some() {
          auth_state.modal.set(crate::state::Modal::Password(entry.id));
          return;
        }
      }
    }
  });
  // cwd 变化随工作区落盘；退出应用时再补一次（关闭窗口不保证走保存路径）。
  let cwd_state = state.clone();
  effect(move || {
    let tabs = cwd_state.tabs.get();
    let _ = cwd_state.active.get();
    for tab in &tabs {
      for entry in tab.entries.borrow().values() {
        let _ = entry.cwd.get();
      }
    }
    cwd_state.request_save_workspace();
  });
  // 本地/WSL shell 正常退出即收起对应格；SSH 断线保留标签交给重连提示。
  let reap_state = state.clone();
  effect(move || {
    for tab in reap_state.tabs.get() {
      let targets: Vec<(crate::workspace::PaneId, bool)> = tab
        .entries
        .borrow()
        .iter()
        .map(|(pane, entry)| {
          (
            *pane,
            entry.kind.is_local() && entry.exit_reason.get() == Some(zhimaterm_session::ExitReason::ShellExit),
          )
        })
        .filter(|(_, close)| *close)
        .collect();
      if let Some((pane, _)) = targets.first() {
        reap_state.close_pane(tab.id, *pane);
        break;
      }
    }
  });
  view()
    .flex_1()
    .flex_col()
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_root))
    .child(app_title_bar())
    .child(
      h_resizable()
        .handle_class("w-px bg-border")
        .flex_1()
        .min_h(px(0.0))
        .child(
          resizable_panel()
            .size(px(340.0))
            .size_range(px(240.0)..px(560.0))
            .child(crate::sidebar::sidebar()),
        )
        .child(resizable_panel().child(main_area(&state))),
    )
    .child(crate::modals::modal_layer())
    // toast 的消息信号必须在自己的 region 里读：Shell 组件体只跑一次，
    // 直接调用会让 set 之后的消息永远画不出来。
    .child(dynamic(move || toast(&state)))
}

fn main_area(state: &Rc<AppState>) -> impl IntoElement {
  let state = state.clone();
  view()
    .flex_1()
    .min_w(px(0.0))
    .min_h(px(0.0))
    .flex_col()
    .child(dynamic(move || {
      let _ = state.layout_rev.get();
      let Some(tab) = state.active_tab() else {
        return view()
          .flex_1()
          .items_center()
          .justify_center()
          .child(
            text("没有活动会话")
              .text_size(ui_text(12.0))
              .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
          )
          .into_element();
      };
      let Some(spec) = tab.layout() else {
        return view().flex_1().into_element();
      };
      view()
        .flex_1()
        .min_h(px(0.0))
        .p(px(2.0))
        .child(render_layout(&spec, &tab))
        .into_element()
    }))
}

/// 搜索条是聚焦终端格右上角的浮层：不占网格高度，也不触发 PTY 重排。
pub fn search_overlay(
  state: &Rc<AppState>,
  entry: &Rc<crate::state::SessionEntry>,
  input: &nsh_core::element::ElementRef,
) -> AnyElement {
  if !state.search_open.get() {
    return view().into_element();
  }
  let query = state.search_query;
  let regex = state.search_regex;
  let outcome = entry.search_result;
  let search_state = state.clone();
  let submit_state = state.clone();
  let close_state = state.clone();
  let regex_state = state.clone();
  let prev_state = state.clone();
  let next_state = state.clone();
  let input = *input;
  floating_card()
    .absolute()
    .top(px(8.0))
    .right(px(8.0))
    .w(px(380.0))
    .px_2()
    .py_2()
    .gap_2()
    .flex_row()
    .items_center()
    .child(
      text_input("搜索终端输出")
        .element_ref(&input)
        .flex_1()
        .value(query)
        .border_color(move || {
          if outcome.get().is_some_and(|result| result.is_invalid()) {
            color(zhimaterm_ui::theme::tokens().danger)
          } else {
            color(zhimaterm_ui::theme::tokens().border_control)
          }
        })
        .on_change(move |text: &str| {
          query.set(text.to_owned());
          search_state.run_search(zhimaterm_terminal::SearchDirection::Forward);
        })
        .on_submit(move |_: &str| {
          submit_state.run_search(zhimaterm_terminal::SearchDirection::Forward);
        }),
    )
    .child(
      text(move || match outcome.get() {
        Some(result) => match result.total() {
          Some(total) => format!("{total}"),
          None => "正则有误".to_owned(),
        },
        None => String::new(),
      })
      .text_size(ui_text(10.0))
      .text_color(move || {
        if outcome.get().is_some_and(|result| result.is_invalid()) {
          color(zhimaterm_ui::theme::tokens().danger_text)
        } else {
          color(zhimaterm_ui::theme::tokens().fg_muted)
        }
      }),
    )
    .child({
      // 正则切换是开关：选中用 warn 底、文字 readable_on 保对比；悬停反馈
      // 只在未选中态给（选中态已有底色信号）。
      let regex_hover = regex;
      view()
        .h(px(24.0))
        .px_2()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .role(nsh_core::AccessibilityRole::Button)
        .accessibility_state(move || nsh_core::AccessibilityState {
          selected: regex.get(),
          ..nsh_core::AccessibilityState::default()
        })
        .bg(move || {
          if regex.get() {
            color(zhimaterm_ui::theme::tokens().bg_warn)
          } else {
            color(zhimaterm_ui::theme::tokens().bg_row)
          }
        })
        .hover(move |s| {
          if regex_hover.get() {
            s
          } else {
            s.bg(move || color(zhimaterm_ui::theme::tokens().bg_hover))
          }
        })
        .active(|s| s.opacity(0.8))
        .on_press(move || {
          regex_state.search_regex.update(|value| *value = !*value);
          regex_state.run_search(zhimaterm_terminal::SearchDirection::Forward);
        })
        .child(text(".*").text_size(ui_text(10.0)).text_color(move || {
          if regex.get() {
            color(zhimaterm_base::theme::readable_on(
              zhimaterm_ui::theme::tokens().bg_warn,
            ))
          } else {
            color(zhimaterm_ui::theme::tokens().fg)
          }
        }))
    })
    .child(icon_svg(icons::CHEVRON_UP, "上一个匹配", move || {
      if outcome
        .get()
        .and_then(|result| result.total())
        .is_some_and(|total| total > 0)
      {
        prev_state.run_search(zhimaterm_terminal::SearchDirection::Backward);
      }
    }))
    .child(icon_svg(icons::CHEVRON_DOWN, "下一个匹配", move || {
      if outcome
        .get()
        .and_then(|result| result.total())
        .is_some_and(|total| total > 0)
      {
        next_state.run_search(zhimaterm_terminal::SearchDirection::Forward);
      }
    }))
    .child(icon_svg(icons::CLOSE, "关闭搜索", move || {
      close_state.close_search()
    }))
    .into_element()
}

fn render_layout(spec: &LayoutSpec, tab: &Rc<crate::state::Tab>) -> AnyElement {
  match spec {
    LayoutSpec::Leaf(pane) => {
      let Some(entry) = tab.entry(*pane) else {
        return view().flex_1().into_element();
      };
      // 格焦点在 TerminalPane 内部按 focus_rev 响应式求值；这里不传
      // 构建期 bool，焦点切换不再重建分屏树。
      terminal_pane()
        .entry_id(entry.id)
        .tab(tab.id)
        .pane(*pane)
        .into_element()
    }
    LayoutSpec::Split {
      axis,
      ratio: _,
      first,
      second,
    } => {
      let first_el = render_layout(first, tab);
      let second_el = render_layout(second, tab);
      let group = if *axis == SplitAxis::SideBySide {
        h_resizable().handle_class("w-px bg-border")
      } else {
        v_resizable().handle_class("h-px bg-border")
      };
      group
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .child(resizable_panel().child(first_el))
        .child(resizable_panel().child(second_el))
        .into_element()
    }
  }
}

fn toast(state: &Rc<AppState>) -> AnyElement {
  let message = state.toast.get();
  let Some(message) = message else {
    return view().into_element();
  };
  floating_card()
    .absolute()
    .bottom(px(18.0))
    .right(px(18.0))
    .max_w(px(520.0))
    .overflow_hidden()
    .child(
      view()
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .w(px(2.0))
        .bg(move || color(zhimaterm_ui::theme::tokens().accent)),
    )
    .child(
      view().px_3().py_2().child(
        text(message)
          .text_size(ui_text(12.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
      ),
    )
    .into_element()
}
