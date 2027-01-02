//! 左侧栏：常驻会话列表（ADR-057、ADR-074、ADR-080）。
//!
//! 宽度由外壳的可调面板决定；这里只画搜索、新建入口与会话列表。所有状态读取
//! 外壳 signal，动作回到 [`AppState`]（ADR-072）。

use std::collections::HashMap;
use std::rc::Rc;

use nsh_base::{ContextMenuEvents, button, context_menu, toolbar};
use nsh_core::prelude::*;
use zhimaterm_base::format::human_bytes;
use zhimaterm_session::ProgressState;
use zhimaterm_ui::scale::{ControlMotion, focus_ring, radius, radius_sm, text_body, text_caption, text_meta};
#[cfg(windows)]
use zhimaterm_ui::widgets::header_icon_svg_accent;
use zhimaterm_ui::widgets::{
  color, empty_state_panel, error_text, header_icon_svg, icon, menu_action, menu_popup_style, middle_ellipsis,
  row_surface, section_label, text_action, text_input, tooltip_bubble,
};

use crate::icons;
use crate::state::{AppState, PortRow, ProcessRow, Tab};

#[component]
pub fn Sidebar() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let header_state = state.clone();
  let filter_ref = element_ref();
  state.sidebar_filter_ref.replace(Some(filter_ref));
  {
    let filter_focus_state = state.clone();
    filter_ref.on_focus_in(move || {
      filter_focus_state.run_panel_focused.set(false);
      filter_focus_state.terminal_search_focused.set(false);
      filter_focus_state.sidebar_filter_focused.set(true);
    });
  }
  {
    let filter_blur_state = state.clone();
    filter_ref.on_focus_out(move || filter_blur_state.sidebar_filter_focused.set(false));
  }
  let filter = state.filter;
  view()
    .test_id("sidebar")
    .w_full()
    .h_full()
    .flex_col()
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
    .child(
      view()
        .flex_none()
        .flex_row()
        .items_center()
        .gap_1()
        .px_2()
        .py_2()
        .border_b_1()
        .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
        .child(
          text_input("搜索会话")
            .test_id("session-filter")
            .element_ref(&filter_ref)
            .flex_1()
            .min_w(px(0.0))
            .value(move || Some(filter.get().into()))
            .on_change(move |text: &String| filter.set(text.to_owned())),
        )
        .child(
          toolbar()
            .flex_row()
            .items_center()
            .gap_1()
            .children(wsl_button(header_state.clone()))
            .child(header_icon_svg(icons::LOCAL, "新建本地会话", move || {
              header_state.open_local();
            })),
        ),
    )
    .child(sessions(&state))
    // 拖拽排序的幻影：挂在应用根部 overlay 层、跟随指针；不参与命中测试，
    // 手势期间的按下仍归行上的 responder（ADR-074 §4）。
    .child(dynamic({
      let state = state.clone();
      move || {
        let Some(drag) = state.tab_drag.get() else {
          return view().into_element();
        };
        let title = state
          .tabs
          .get()
          .into_iter()
          .find(|tab| tab.id == drag.tab_id)
          .map(|tab| tab.title())
          .unwrap_or_default();
        let (x, y) = drag.pointer;
        let width = drag.row_width.max(120.0);
        nsh_core::element::overlay()
          .inset_0()
          .pointer_events(PointerEvents::None)
          .child(
            view()
              .test_id("sidebar-drag-ghost")
              .absolute()
              .left(px(x + 10.0))
              .top(px(y - 16.0))
              .w(px(width))
              .px_2()
              .py_2()
              .rounded(radius())
              .border_1()
              .border_color(move || color(zhimaterm_ui::theme::tokens().border_default))
              .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
              .child(
                middle_ellipsis(title)
                  .text_size(text_body())
                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
              ),
          )
          .into_element()
      }
    }))
}

#[cfg(windows)]
fn wsl_button(state: Rc<AppState>) -> Option<impl IntoElement> {
  // 与本地入口同一控制台图形、accent 色区分（旧界面基线，ADR-056 入口形态）
  Some(header_icon_svg_accent(icons::LOCAL, "WSL 管理", move || {
    state.open_wsl_manager();
  }))
}

#[cfg(not(windows))]
fn wsl_button(_state: Rc<AppState>) -> Option<AnyElement> {
  None
}

fn sessions(state: &Rc<AppState>) -> AnyElement {
  // 列表容器持焦（ADR-061 §1）：⌘⇧E 与键盘路径的落点；on_focus/on_blur 是
  // 自身事件，不随行点击冒泡——点击行把焦点交给行后，容器 blur 会交还
  // 终端自动对焦权（格内 effect 的门控条件）。
  let list_ref = element_ref();
  state.session_list_ref.replace(Some(list_ref));
  let focus_in_state = state.clone();
  let focus_out_state = state.clone();
  let keys_state = state.clone();
  view()
    .flex_1()
    .min_h(px(0.0))
    .flex_col()
    .child(dynamic({
      let state = state.clone();
      move || match state.workspace_error.get() {
        Some(message) => view().px_2().pb_2().child(error_text(message)).into_element(),
        None => view().into_element(),
      }
    }))
    .child(
      scroll()
        .test_id("session-list")
        .focusable(true)
        .element_ref(&list_ref)
        .on_focus(move || {
          focus_in_state.session_list_focused.set(true);
          focus_in_state.run_panel_focused.set(false);
          focus_in_state.sidebar_filter_focused.set(false);
          focus_in_state.terminal_search_focused.set(false);
        })
        .on_blur(move || focus_out_state.session_list_focused.set(false))
        .flex_1()
        .min_h(px(0.0))
        .child(dynamic({
          let state = state.clone();
          move || {
            let tabs = state.visible_tabs();
            // 过滤后一行不剩：占位提示与清空入口（旧界面基线形态：横排一行，
            // 清空只动搜索框不碰会话）。空列表无需占位——关掉最后一个标签
            // 会自动开本地会话，窗口不会留成空的。
            if tabs.is_empty() {
              if state.filter.get().trim().is_empty() {
                return view().into_element();
              }
              let clear_state = state.clone();
              return view()
                .px_2()
                .py_2()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                  text("无匹配会话")
                    .text_size(text_meta())
                    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
                )
                .child(text_action(
                  "清空搜索",
                  move || color(zhimaterm_ui::theme::tokens().accent),
                  move || clear_state.filter.set(String::new()),
                ))
                .into_element();
            }
            let tabs = Rc::new(tabs);
            let order = Rc::new(tabs.iter().map(|tab| tab.id).collect::<Vec<_>>());
            // 可见顺序变化时整表换代：NSH 的 keyed diff 保持物理槽位，
            // 只改行索引；换代让布局树序与拖拽/过滤后的领域顺序一致。
            let list_key = format!(
              "sessions:{}",
              order.iter().map(usize::to_string).collect::<Vec<_>>().join(":")
            );
            let count_tabs = tabs.clone();
            let key_tabs = tabs.clone();
            let row_tabs = tabs.clone();
            let row_order = order.clone();
            let row_state = state.clone();
            list(
              move || count_tabs.len(),
              move |at| {
                let tabs = row_tabs.clone();
                let order = row_order.clone();
                let state = row_state.clone();
                dynamic(move || {
                  let index = at.index();
                  let Some(tab) = tabs.get(index).cloned() else {
                    return view().into_element();
                  };
                  session_row(state.clone(), tab, index, tabs.len(), order.clone())
                })
              },
            )
            .key(list_key)
            .w_full()
            .key_at(move |index| key_tabs[index].id)
            .estimated_item_size(px(SESSION_ROW_HEIGHT))
            .content_padding_x(px(8.0))
            .viewport(ListViewport::Parent)
            .into_element()
          }
        })),
    )
    // 列表持焦时才挂键盘接管表：↑↓ 循环切会话、Home/End 跳首尾，焦点
    // 全程留在列表；Enter/Esc 把焦点交给聚焦格终端（ADR-061 §1）。
    .child(when(
      {
        let when_state = keys_state.clone();
        move || when_state.session_list_focused.get() && when_state.modal.get().is_none()
      },
      move || session_list_keys(keys_state.clone()),
    ))
    .into_element()
}

/// 列表持焦时消费的键。方向键在这里被吃掉，不漏进 shell、也不移动焦点。
#[derive(Clone, Copy, PartialEq)]
enum ListKey {
  Up,
  Down,
  Home,
  End,
  Return,
  Escape,
}

fn session_list_keys(state: Rc<AppState>) -> impl IntoElement {
  /// ↑↓ 循环切换活动会话；焦点留在列表（格内 effect 会跳过自动对焦）。
  fn cycle(state: &Rc<AppState>, delta: isize) {
    let tabs = state.visible_tabs();
    if tabs.len() < 2 {
      return;
    }
    let current = state
      .active
      .get()
      .and_then(|id| tabs.iter().position(|tab| tab.id == id))
      .unwrap_or(0) as isize;
    let next = (current + delta).rem_euclid(tabs.len() as isize) as usize;
    state.activate(tabs[next].id);
  }
  fn edge(state: &Rc<AppState>, last: bool) {
    let tabs = state.visible_tabs();
    let Some(tab) = (if last { tabs.last() } else { tabs.first() }).cloned() else {
      return;
    };
    state.activate(tab.id);
  }
  for (stroke, repeat, action) in [
    ("up", true, ListKey::Up),
    ("down", true, ListKey::Down),
    ("home", false, ListKey::Home),
    ("end", false, ListKey::End),
    ("enter", false, ListKey::Return),
    ("esc", false, ListKey::Escape),
  ] {
    let state = state.clone();
    on_key_with(
      stroke,
      nsh_core::element::KeyOptions {
        when: nsh_core::keymap::When::Always,
        repeat,
        over_focused: nsh_core::keymap::OverFocused::Always,
        ..Default::default()
      },
      move |_| match action {
        ListKey::Up => cycle(&state, -1),
        ListKey::Down => cycle(&state, 1),
        ListKey::Home => edge(&state, false),
        ListKey::End => edge(&state, true),
        // Enter/Esc 是出口：焦点交给聚焦格终端，列表随 blur 交还接管权。
        ListKey::Return | ListKey::Escape => state.focus_active_terminal(),
      },
    );
  }
  view()
}

/// 会话行高度（`row_surface` 的 42 + 下方 2px 间距）：拖拽位移换算用。
const SESSION_ROW_HEIGHT: f32 = 44.0;
/// 按下后移动超过这个距离才接管手势，短按仍是激活会话。
const DRAG_SLOP: f32 = 4.0;

/// 进度徽标的语义色调：普通进度 accent、错误 danger、暂停 muted（UX-36）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProgressTone {
  Active,
  Danger,
  Muted,
}

/// 会话行进度徽标：文案与色调只由 OSC 9;4 状态决定。`Remove` 不显示；
/// 不确定态显示「进行中」；百分比与错误/暂停沿用状态自身数值。
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProgressBadge {
  label: String,
  tone: ProgressTone,
}

fn progress_badge(state: ProgressState) -> Option<ProgressBadge> {
  let format_percent = |value: Option<u8>| value.map(|value| format!("{value}%")).unwrap_or_default();
  let badge = match state {
    ProgressState::Remove => return None,
    ProgressState::Set { percent: None } | ProgressState::Indefinite => ProgressBadge {
      label: "进行中".to_owned(),
      tone: ProgressTone::Active,
    },
    ProgressState::Set { percent } => ProgressBadge {
      label: format_percent(percent),
      tone: ProgressTone::Active,
    },
    ProgressState::Error { percent } => ProgressBadge {
      label: match percent {
        Some(value) => format!("错误 {value}%"),
        None => "错误".to_owned(),
      },
      tone: ProgressTone::Danger,
    },
    ProgressState::Pause { percent } => ProgressBadge {
      label: match percent {
        Some(value) => format!("暂停 {value}%"),
        None => "暂停".to_owned(),
      },
      tone: ProgressTone::Muted,
    },
  };
  Some(badge)
}

fn progress_color(tone: ProgressTone) -> u32 {
  match tone {
    ProgressTone::Active => zhimaterm_ui::theme::tokens().accent,
    ProgressTone::Danger => zhimaterm_ui::theme::tokens().danger,
    ProgressTone::Muted => zhimaterm_ui::theme::tokens().fg_muted,
  }
}

fn notification_mark(tab_id: usize) -> impl IntoElement {
  view()
    .flex_none()
    .test_id(format!("notification-mark:{tab_id}").as_str())
    .child(
      icon(icons::MESSAGE, 12.0)
        .text_color(move || color(zhimaterm_ui::theme::tokens().accent))
        .accessibility_elements_hidden(true),
    )
}

fn progress_mark(tab_id: usize, badge: ProgressBadge) -> impl IntoElement {
  let tone = badge.tone;
  view()
    .flex_none()
    .test_id(format!("progress-badge:{tab_id}").as_str())
    .child(
      text(badge.label)
        .text_size(text_meta())
        .text_color(move || color(progress_color(tone))),
    )
}

fn session_row(state: Rc<AppState>, tab: Rc<Tab>, index: usize, count: usize, order: Rc<Vec<usize>>) -> AnyElement {
  let selected = {
    let state = state.clone();
    let id = tab.id;
    move || state.active.get() == Some(id)
  };
  let click_state = state.clone();
  let close_state = state.clone();
  let id = tab.id;
  let close_tab = tab.clone();
  let title_tab = tab.clone();
  let status_tab = tab.clone();
  let bell_tab = tab.clone();
  let notification_tab = tab.clone();
  let progress_tab = tab.clone();
  let tooltip_tab = tab.clone();
  let selected_title = selected.clone();
  let grant_state = state.clone();
  let move_state = state.clone();
  let release_state = state.clone();
  let terminate_state = state.clone();
  let drag_order = order;
  let drag_id = id;
  let drag_index = index;
  let drag_count = count;
  let menu_state = state.clone();
  let menu_open_state = state.clone();
  let menu_event_state = state.clone();
  let drag_over = move || {
    // 落点行高亮（旧界面基线的 bg_drag）：拖拽目标与起点不同才提示。
    state
      .tab_drag
      .get()
      .is_some_and(|drag| drag.tab_id != drag_id && drag.target_index == drag_index)
  };
  // 被拖行的宽度：幻影在根部 overlay 没有父宽度约束，靠布局回调记下。
  let row_width = signal(0.0f32);
  let grant_width = row_width;
  let row = row_surface(selected.clone(), move || click_state.activate(id))
    // 行锚点带 id（ADR-074 §1）：无头测试按行定位，重名 id 无法区分行。
    .test_id(format!("session-row:{id}").as_str())
    .relative()
    .on_layout(move |bounds: &Bounds<Points>| grant_width.set(bounds.size.width.0))
    // 行底色之上叠落点高亮：第一个 child 在文字之下，不挡内容。
    .child(
      view()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_0()
        .rounded(radius())
        .bg(move || {
          if drag_over() {
            color(zhimaterm_ui::theme::tokens().bg_drag)
          } else {
            AdaptiveColor::TRANSPARENT
          }
        })
        .pointer_events(PointerEvents::None),
    )
    // 自绘拖拽排序：移动超过阈值才接管手势，短按仍只激活会话。目标行
    // 按固定行高从总位移换算，并用拖拽开始时的可见顺序取其 id——过滤
    // 列表与滚动都不会让下标错位到别的会话。
    .claim_touches(TouchClaim::on_move().ask(move |request: &ClaimRequest| {
      let moved = request.event.gesture.delta;
      if moved.x.0.hypot(moved.y.0) >= DRAG_SLOP {
        request.claim();
      }
    }))
    .keep_touches(true)
    .on_responder_grant(move |event: &ResponderEvent| {
      grant_state.tab_drag.set(Some(crate::state::TabDragState {
        tab_id: drag_id,
        start_y: event.page.y.0,
        order: drag_order.clone(),
        start_index: drag_index,
        target_index: drag_index,
        pointer: (event.page.x.0, event.page.y.0),
        row_width: grant_width.get_untracked(),
      }));
    })
    .on_responder_move(move |event: &ResponderEvent| {
      let Some(mut drag) = move_state.tab_drag.get_untracked() else {
        return;
      };
      if drag.tab_id != drag_id {
        return;
      }
      drag.pointer = (event.page.x.0, event.page.y.0);
      let target = drag_target_index(drag.start_index, drag_count, event.page.y.0 - drag.start_y);
      if target != drag.target_index {
        drag.target_index = target;
      }
      // 目标行有半行阈值，但幻影必须逐次跟手；只在换位时更新信号会让
      // 阈值内的移动停在旧指针位置。
      move_state.tab_drag.set(Some(drag));
    })
    .on_responder_release(move |_event: &ResponderEvent| {
      let current = release_state.tab_drag.get_untracked();
      if let Some(drag) = current.filter(|drag| drag.tab_id == drag_id) {
        if drag.target_index != drag.start_index
          && let Some(target_id) = drag.order.get(drag.target_index).copied()
        {
          release_state.move_tab(drag_id, target_id);
          release_state.request_save_workspace();
        }
        release_state.tab_drag.set(None);
      }
    })
    .on_responder_terminate(move |_event: &ResponderEvent| {
      terminate_state.tab_drag.set(None);
    })
    // 响铃在标题之前，仅图标（flex_none 不吃标题宽度）；铃是 SVG 图标，
    // 用 warn 语义色，主题切换随 currentColor 走（设计指南：图标不写字形/emoji）。
    .child(when(
      move || bell_tab.has_bell(),
      move || {
        icon(icons::BELL, 12.0)
          .text_color(move || color(zhimaterm_ui::theme::tokens().warn))
          .accessibility_elements_hidden(true)
      },
    ))
    // 后台通知紧邻响铃：通知用 accent 色，仍然是纯 SVG，不用 emoji/字形。
    .child(when(
      move || notification_tab.has_notification(),
      move || notification_mark(id),
    ))
    // 进度不抢焦点：只作为标题前的只读徽标，按状态固定文案与语义色。
    .child(dynamic({
      let tab = progress_tab.clone();
      move || {
        let Some(badge) = tab.progress().and_then(progress_badge) else {
          return view().into_element();
        };
        progress_mark(id, badge).into_element()
      }
    }))
    .child(
      // 标题保持单行；超长时保留首尾、从中间省略，块高固定并垂直居中。
      view()
        .flex_1()
        .min_w(px(0.0))
        .h(px(32.0))
        .justify_center()
        .flex_col()
        .child(
          middle_ellipsis(move || title_tab.title())
            .min_w(px(0.0))
            .text_size(text_body())
            .text_color(move || {
              if selected_title() {
                color(zhimaterm_base::theme::readable_on(
                  zhimaterm_ui::theme::tokens().bg_accent,
                ))
              } else if status_tab.status().is_over() {
                color(zhimaterm_ui::theme::tokens().fg_muted)
              } else {
                color(zhimaterm_ui::theme::tokens().fg_value)
              }
            }),
        ),
    )
    // 悬停出完整标题：截断的路径要能看全（旧界面基线的行 tooltip）。
    .tooltip(tooltip_bubble(move || tooltip_tab.title()))
    .child(header_icon_svg(icons::CLOSE, "关闭会话", move || {
      // 在点击时实时判断：渲染后进入 vim/前台进程时也要弹确认。
      if close_tab.needs_confirmation(None) {
        close_state
          .modal
          .set(crate::state::Modal::ConfirmClose { tab: id, pane: None });
      } else {
        close_state.close_tab(id);
      }
    }))
    .into_element();
  context_menu()
    .trigger(row)
    .open(move || Some(menu_open_state.context_menu_tab.get() == Some(id)))
    .on_open_change(move |event: &ContextMenuEvents| {
      if let ContextMenuEvents::OpenChange(open, _) = event {
        if *open {
          menu_event_state.context_menu_tab.set(Some(id));
        } else if menu_event_state.context_menu_tab.get_untracked() == Some(id) {
          menu_event_state.context_menu_tab.set(None);
        }
      }
    })
    .popup_style(menu_popup_style)
    .child(menu_action("重命名", false, move || {
      menu_state.modal.set(crate::state::Modal::RenameTab(id));
    }))
    .into_element()
}

/// 拖拽位移换算目标行：按固定行高从总位移取整步进，夹取在可见范围内。
/// 纯函数：单测与人工验收外的回归都走它。
fn drag_target_index(start_index: usize, count: usize, delta_y: f32) -> usize {
  let steps = (delta_y / SESSION_ROW_HEIGHT).round() as isize;
  (start_index as isize + steps).clamp(0, count as isize - 1) as usize
}

/// 进程树的一级缩进：固定设计值，不随界面字号放大。
const TREE_INDENT: f32 = 12.0;

/// 运行面板的通用空态：标题 + 说明两行，居中。
fn sidebar_empty(title: &str, note: &str) -> AnyElement {
  view()
    .flex_1()
    .h_full()
    .px_4()
    .flex_col()
    .child(empty_state_panel(title.to_owned(), note.to_owned()))
    .into_element()
}

#[derive(Clone, Debug, PartialEq)]
enum RunPanelItem {
  Process(ProcessRow),
  PortsHeader,
  PortsUnavailable(String),
  Port {
    row: PortRow,
    name: String,
    target: Option<ProcessRow>,
  },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RunPanelKey {
  Process(u32),
  Port { pid: u32, port: u16 },
  PortsHeader,
  PortsUnavailable,
}

impl RunPanelItem {
  fn key(&self) -> RunPanelKey {
    match self {
      RunPanelItem::Process(row) => RunPanelKey::Process(row.pid),
      RunPanelItem::PortsHeader => RunPanelKey::PortsHeader,
      RunPanelItem::PortsUnavailable(_) => RunPanelKey::PortsUnavailable,
      RunPanelItem::Port { row, .. } => RunPanelKey::Port {
        pid: row.pid,
        port: row.port,
      },
    }
  }
}

fn run_panel_items(
  rows: &[ProcessRow],
  ports: &[PortRow],
  port_names: &HashMap<u32, String>,
  ports_error: Option<String>,
) -> Vec<RunPanelItem> {
  let mut items = rows.iter().cloned().map(RunPanelItem::Process).collect::<Vec<_>>();
  if ports_error.is_some() || !ports.is_empty() {
    items.push(RunPanelItem::PortsHeader);
  }
  if let Some(reason) = ports_error {
    items.push(RunPanelItem::PortsUnavailable(reason));
    return items;
  }
  items.extend(ports.iter().map(|row| {
    let name = port_names
      .get(&row.pid)
      .cloned()
      .unwrap_or_else(|| "未知进程".to_owned());
    let target = rows.iter().find(|process| process.pid == row.pid).cloned();
    RunPanelItem::Port {
      row: row.clone(),
      name,
      target,
    }
  }));
  items
}

fn process_row(state: &Rc<AppState>, entry_id: usize, row: ProcessRow) -> AnyElement {
  let row_for_click = row.clone();
  let depth = row.depth;
  let pid = row.pid;
  let detail = row
    .command
    .clone()
    .or_else(|| row.exe_path.clone())
    .filter(|detail| detail != &row.name);
  let selected_row = state.probe_selected;
  let open_state = state.clone();
  let focus_state = state.clone();
  let focus_ref = element_ref();
  let mono_font = state.font_family;
  let row_label = format!("查看 {} 的进程详情", row.name);
  let row = button()
    .w_full()
    .flex_row()
    .items_center()
    .gap_2()
    .pl(px(10.0 + depth as f32 * TREE_INDENT))
    .pr_2()
    .py(px(2.0))
    .rounded(radius_sm())
    .test_id(&format!("process-row:{pid}"))
    .accessibility_label(row_label)
    .focus_visible(focus_ring)
    .element_ref(&focus_ref)
    .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_hover)))
    .bg(move || {
      if selected_row.get().is_some_and(|selected| selected.pid == pid) {
        color(zhimaterm_ui::theme::tokens().bg_hover)
      } else {
        AdaptiveColor::TRANSPARENT
      }
    })
    .on_press(move || open_state.open_process_detail(entry_id, row_for_click.clone()))
    .control_motion()
    .when(depth > 0, |row| {
      row.child(icon(icons::TREE_ELBOW, 12.0).text_color(move || color(zhimaterm_ui::theme::tokens().fg_dim)))
    })
    .child(
      view()
        .flex_1()
        .min_w(px(0.0))
        .flex_col()
        .items_stretch()
        .gap(px(2.0))
        .child(
          view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
              middle_ellipsis(row.name)
                .flex_1()
                .min_w(px(0.0))
                .font_family(move || {
                  mono_font
                    .get()
                    .map(SharedString::from)
                    .unwrap_or_else(|| SharedString::from("monospace"))
                })
                .text_size(text_meta())
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
            )
            .child(
              text(pid.to_string())
                .text_size(text_caption())
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
            )
            .child(
              text(row.rss_bytes.map(human_bytes).unwrap_or_default())
                .text_size(text_meta())
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
            ),
        )
        .children(detail.map(|detail| {
          middle_ellipsis(detail)
            .font_family(move || {
              mono_font
                .get()
                .map(SharedString::from)
                .unwrap_or_else(|| SharedString::from("monospace"))
            })
            .text_size(text_caption())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
            .into_element()
        })),
    )
    .into_element();
  focus_ref.on_focus_in(move || {
    focus_state.run_panel_focused.set(true);
    focus_state.sidebar_filter_focused.set(false);
    focus_state.terminal_search_focused.set(false);
  });
  row
}

fn port_row(state: &Rc<AppState>, row: PortRow, name: String, target: Option<ProcessRow>) -> AnyElement {
  let selected = state.probe_selected;
  let focus_state = state.clone();
  let focus_ref = element_ref();
  let pid = row.pid;
  let port = row.port;
  let row = button()
    .w_full()
    .flex_row()
    .items_center()
    .gap_2()
    .px_2()
    .py(px(2.0))
    .rounded(radius_sm())
    .test_id(&format!("port-row:{port}:{pid}"))
    .focus_visible(focus_ring)
    .element_ref(&focus_ref)
    .control_motion()
    .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_hover)))
    .accessibility_label(format!("端口 {port} 的进程"))
    .on_press(move || selected.set(target.clone()))
    .child(
      text(port.to_string())
        .text_size(text_caption())
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
    )
    .child(
      middle_ellipsis(row.addrs.join(", "))
        .flex_1()
        .min_w(px(0.0))
        .text_size(text_caption())
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .child(
      text(format!("{name} · {pid}"))
        .text_size(text_caption())
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .into_element();
  focus_ref.on_focus_in(move || {
    focus_state.run_panel_focused.set(true);
    focus_state.sidebar_filter_focused.set(false);
    focus_state.terminal_search_focused.set(false);
  });
  row
}

fn run_panel_row(state: &Rc<AppState>, entry_id: usize, item: Option<RunPanelItem>) -> AnyElement {
  match item {
    Some(RunPanelItem::Process(row)) => process_row(state, entry_id, row),
    Some(RunPanelItem::PortsHeader) => view()
      .w_full()
      .px_2()
      .py_2()
      .border_t_1()
      .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
      .child(section_label("监听端口"))
      .into_element(),
    Some(RunPanelItem::PortsUnavailable(reason)) => view()
      .w_full()
      .px_2()
      .pb_2()
      .child(
        text(format!("端口不可用：{reason}"))
          .text_size(text_caption())
          .text_color(move || color(zhimaterm_ui::theme::tokens().warn)),
      )
      .into_element(),
    Some(RunPanelItem::Port { row, name, target }) => port_row(state, row, name, target),
    None => view().into_element(),
  }
}

pub(crate) fn run_panel(state: &Rc<AppState>) -> AnyElement {
  let Some(tab) = state.active_tab() else {
    return sidebar_empty("没有活动会话", "打开或切换一个会话后再看运行信息");
  };
  let Some(entry) = tab.focused_entry() else {
    return view().into_element();
  };
  #[cfg(windows)]
  if matches!(entry.kind, crate::state::SessionKind::Wsl { .. }) {
    return sidebar_empty("WSL 会话没有运行面板", "进程树在 Linux 子系统里，宿主侧枚举不到");
  }
  let entry_id = entry.id;
  let rows = entry.probe_rows.get();
  let port_names: HashMap<u32, String> = rows.iter().map(|row| (row.pid, row.name.clone())).collect();
  let ports = entry.probe_ports.get();
  let ports_error = entry.probe_ports_error.get();
  let error = entry.probe_error;
  let total: u64 = rows.iter().filter_map(|row| row.rss_bytes).sum();
  let body = if let Some(message) = error.get() {
    view()
      .flex_1()
      .items_center()
      .justify_center()
      .p_3()
      .child(
        text(message)
          .text_size(text_meta())
          .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
      )
      .into_element()
  } else if rows.is_empty() {
    return sidebar_empty("进程探针准备中", "PTY 就绪后开始采样");
  } else {
    let items = Rc::new(run_panel_items(&rows, &ports, &port_names, ports_error));
    let count_items = items.clone();
    let key_items = items.clone();
    let row_items = items.clone();
    let row_state = state.clone();
    list(
      move || count_items.len(),
      move |at| {
        let items = row_items.clone();
        let state = row_state.clone();
        dynamic(move || run_panel_row(&state, entry_id, items.get(at.index()).cloned()))
      },
    )
    .test_id("run-panel-list")
    .w_full()
    .flex_1()
    .min_h(px(0.0))
    .key_at(move |index| key_items[index].key())
    .estimated_item_size(px(32.0))
    .into_element()
  };
  view()
    .w_full()
    .flex_1()
    .min_h(px(0.0))
    .flex_col()
    .child(
      view()
        .w_full()
        .flex_none()
        .px_2()
        .py_2()
        .flex_row()
        .items_center()
        .gap_2()
        .border_b_1()
        .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
        .child(
          text("本地进程")
            .text_size(text_body())
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
        )
        .child(
          text(move || {
            if error.get().is_some() {
              "不可用".to_owned()
            } else if rows.is_empty() {
              "采样中…".to_owned()
            } else {
              format!("{} 个进程 · 合计 {}", rows.len(), human_bytes(total))
            }
          })
          .flex_1()
          .min_w(px(0.0))
          .truncate()
          .text_size(text_meta())
          .text_color(move || {
            if error.get().is_some() {
              color(zhimaterm_ui::theme::tokens().danger_text)
            } else {
              color(zhimaterm_ui::theme::tokens().fg_muted)
            }
          }),
        ),
    )
    .child(body)
    .into_element()
}

#[cfg(test)]
mod tests {
  use nsh_core::geometry::{Points, size};
  use nsh_core::prelude::*;
  use nsh_engine::EngineConfig;
  use nsh_testing::Headless;
  use zhimaterm_session::ProgressState;

  use super::{ProgressBadge, ProgressTone, drag_target_index, notification_mark, progress_badge, progress_mark};

  #[component]
  fn RowMarksHarness() -> impl IntoElement {
    view()
      .test_id("session-row-marks")
      .h(px(42.0))
      .flex_row()
      .items_center()
      .gap_2()
      .child(notification_mark(42))
      .child(progress_mark(
        42,
        ProgressBadge {
          label: "42%".to_owned(),
          tone: ProgressTone::Active,
        },
      ))
  }

  #[test]
  fn notification_and_progress_marks_render_inside_the_session_row() {
    let config = EngineConfig {
      viewport: size(Points(320.0), Points(120.0)),
      ..EngineConfig::new(nsh_testing::windowed_root::<RowMarksHarness>())
    };
    let mut app = Headless::start(config).unwrap();
    app.wait_for("id:session-row-marks").unwrap();
    app.wait_for("id:notification-mark:42").unwrap();
    app.wait_for("id:progress-badge:42").unwrap();
    let nodes = app.screen().layout_nodes();
    let row = nodes
      .iter()
      .find(|node| node.test_id.as_deref() == Some("session-row-marks"))
      .expect("会话行");
    for test_id in ["notification-mark:42", "progress-badge:42"] {
      let mark = nodes
        .iter()
        .find(|node| node.test_id.as_deref() == Some(test_id))
        .unwrap_or_else(|| panic!("{test_id} 在行内渲染"));
      assert!(!mark.hidden, "{test_id} 可见");
      let row_left = f32::from(row.bounds.origin.x);
      let row_right = row_left + f32::from(row.bounds.size.width);
      let mark_left = f32::from(mark.bounds.origin.x);
      let mark_right = mark_left + f32::from(mark.bounds.size.width);
      assert!(
        mark_left >= row_left && mark_right <= row_right,
        "{test_id} 落在会话行内：行 [{row_left}, {row_right}]，标记 [{mark_left}, {mark_right}]"
      );
    }
    assert!(app.screen().shows("42%"), "进度徽标文字可见");
  }

  #[test]
  fn drag_target_moves_by_row_heights_and_clamps() {
    assert_eq!(drag_target_index(0, 3, 44.0), 1);
    assert_eq!(drag_target_index(0, 3, 66.0), 2);
    assert_eq!(drag_target_index(2, 3, -500.0), 0, "首端夹住");
    assert_eq!(drag_target_index(2, 3, 500.0), 2, "尾端夹住");
    assert_eq!(drag_target_index(0, 3, 21.0), 0, "半行以内不算换位");
  }

  #[test]
  fn progress_badge_maps_each_osc_state() {
    assert_eq!(progress_badge(ProgressState::Remove), None);
    assert_eq!(
      progress_badge(ProgressState::Set { percent: Some(37) }),
      Some(ProgressBadge {
        label: "37%".to_owned(),
        tone: ProgressTone::Active,
      })
    );
    assert_eq!(
      progress_badge(ProgressState::Indefinite),
      Some(ProgressBadge {
        label: "进行中".to_owned(),
        tone: ProgressTone::Active,
      })
    );
    assert_eq!(
      progress_badge(ProgressState::Set { percent: None }),
      Some(ProgressBadge {
        label: "进行中".to_owned(),
        tone: ProgressTone::Active,
      })
    );
    assert_eq!(
      progress_badge(ProgressState::Error { percent: Some(80) }),
      Some(ProgressBadge {
        label: "错误 80%".to_owned(),
        tone: ProgressTone::Danger,
      })
    );
    assert_eq!(
      progress_badge(ProgressState::Error { percent: None }),
      Some(ProgressBadge {
        label: "错误".to_owned(),
        tone: ProgressTone::Danger,
      })
    );
    assert_eq!(
      progress_badge(ProgressState::Pause { percent: None }),
      Some(ProgressBadge {
        label: "暂停".to_owned(),
        tone: ProgressTone::Muted,
      })
    );
    assert_eq!(
      progress_badge(ProgressState::Pause { percent: Some(40) }),
      Some(ProgressBadge {
        label: "暂停 40%".to_owned(),
        tone: ProgressTone::Muted,
      })
    );
  }
}
