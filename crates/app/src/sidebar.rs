//! 左侧栏：会话 / 运行 / SFTP 三段（ADR-057、ADR-067、ADR-074）。
//!
//! 三段共用同一宽度，由外壳的可调面板决定；这里只画内容。所有状态读取
//! 外壳 signal，动作回到 [`AppState`]（ADR-072）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use nsh_core::element::ImageSrc;
use nsh_core::element::desktop::{MenuItem, popup_menu_at};
use nsh_core::{
  file_dialog::{OpenDialog, SaveDialog},
  prelude::*,
};
use zhimaterm_base::format::{file_size, human_bytes, human_rate};
use zhimaterm_session::sftp::RemoteEntry;
use zhimaterm_ui::scale::ui_text;
use zhimaterm_ui::widgets::{
  color, compact_row, danger_button, empty_state_panel, error_text, floating_card, header_icon_svg,
  header_icon_svg_accent, icon_svg, primary_button, row_surface, secondary_button, section_label, segment, segment_bar,
  segment_with_badge, text_action, text_input,
};

use crate::icons;
use crate::state::{AppState, Modal, RemoteRow, SidebarSegment, Tab};

#[component]
pub fn Sidebar() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let header_state = state.clone();
  let filter = state.filter;
  // 运行段徽点：聚焦格任一转发规则失败或 agent 转发失败（ADR-067 §2）。
  let run_badge_state = header_state.clone();
  // SFTP 段徽点：聚焦格的操作历史有没看过的新条目；打开历史模态即清。
  let sftp_badge_state = header_state.clone();
  view()
    .test_id("sidebar")
    .w_full()
    .h_full()
    .flex_col()
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
    .border_r_1()
    .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
    .child(
      view()
        .flex_none()
        .flex_row()
        .items_center()
        .gap_1()
        .px(px(8.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
        .child(segment_bar(
          view()
            .flex_row()
            .child(segment(
              "会话",
              {
                let state = header_state.clone();
                move || state.sidebar.get() == SidebarSegment::Sessions
              },
              {
                let state = header_state.clone();
                move || state.set_sidebar(SidebarSegment::Sessions)
              },
            ))
            .child(view().test_id("segment-run").child(segment_with_badge(
              "运行",
              {
                let state = header_state.clone();
                move || state.sidebar.get() == SidebarSegment::Run
              },
              {
                let state = header_state.clone();
                move || state.set_sidebar(SidebarSegment::Run)
              },
              move || {
                run_badge_state
                  .active_entry()
                  .is_some_and(|entry| entry.forward_attention())
              },
            )))
            .child(view().test_id("segment-sftp").child(segment_with_badge(
              "SFTP",
              {
                let state = header_state.clone();
                move || state.sidebar.get() == SidebarSegment::Sftp
              },
              {
                let state = header_state.clone();
                move || state.set_sidebar(SidebarSegment::Sftp)
              },
              move || {
                let Some(entry) = sftp_badge_state.active_entry() else {
                  return false;
                };
                entry.history_rev.get();
                entry.history.borrow().has_fresh()
              },
            ))),
        ))
        .child(view().flex_1())
        .child(header_icon_svg(icons::SSH, "SSH 会话", {
          let state = header_state.clone();
          move || state.open_connect()
        }))
        .children(wsl_button(header_state.clone()))
        .child(header_icon_svg(icons::LOCAL, "新建本地会话", move || {
          header_state.open_local();
        })),
    )
    .child(view().flex_1().min_h(px(0.0)).child(dynamic({
      let state = state.clone();
      move || {
        let _ = state.active.get();
        let _ = state.layout_rev.get();
        // 运行段/SFTP 段展示聚焦格的会话：格焦点切换也要刷新。
        let _ = state.focus_rev.get();
        match state.sidebar.get() {
          SidebarSegment::Sessions => sessions(&state),
          SidebarSegment::Run => run_panel(&state),
          SidebarSegment::Sftp => sftp_panel(),
        }
      }
    })))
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
              .px(px(8.0))
              .py(px(6.0))
              .rounded(px(5.0))
              .border_1()
              .border_color(move || color(zhimaterm_ui::theme::tokens().border_default))
              .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
              .child(
                text(title)
                  .number_of_lines(1)
                  .text_size(ui_text(12.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
              ),
          )
          .into_element()
      }
    }))
    // 右键锚定菜单（ADR-074 §3）：遮罩盖全窗、点遮罩只收菜单；菜单卡片吃掉
    // 自己上的按下（on_press 空实现），点条目收菜单并开重命名模态。
    .child(dynamic({
      let state = state.clone();
      move || {
        let Some((tab_id, x, y)) = state.sidebar_menu.get() else {
          return view().into_element();
        };
        let mask_state = state.clone();
        let item_state = state.clone();
        nsh_core::element::overlay()
          .inset_0()
          .test_id("sidebar-context-menu")
          .on_press(move || mask_state.sidebar_menu.set(None))
          .child(
            floating_card()
              .absolute()
              .left(px(x))
              .top(px(y))
              .w(px(120.0))
              .p(px(4.0))
              .on_press(|| {})
              .child(
                view()
                  .test_id("sidebar-menu-rename")
                  .h(px(26.0))
                  .px(px(8.0))
                  .items_center()
                  .rounded(px(4.0))
                  .role(nsh_core::AccessibilityRole::Button)
                  .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_hover)))
                  .active(|s| s.opacity(0.75))
                  .on_press(move || {
                    item_state.sidebar_menu.set(None);
                    item_state.modal.set(crate::state::Modal::RenameTab(tab_id));
                  })
                  .child(
                    text("重命名")
                      .text_size(ui_text(11.0))
                      .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
                  ),
              ),
          )
          .into_element()
      }
    }))
}

#[cfg(windows)]
fn wsl_button(state: Rc<AppState>) -> Option<impl IntoElement> {
  // 与本地入口同一控制台图形、accent 色区分（GPUI 基线，ADR-056 入口形态）
  Some(header_icon_svg_accent(icons::LOCAL, "WSL 管理", move || {
    state.open_wsl_manager();
  }))
}

#[cfg(not(windows))]
fn wsl_button(_state: Rc<AppState>) -> Option<AnyElement> {
  None
}

fn sessions(state: &Rc<AppState>) -> AnyElement {
  let filter = state.filter;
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
    .child(
      view().px(px(6.0)).pt(px(8.0)).pb(px(6.0)).child(
        text_input("搜索会话")
          .test_id("session-filter")
          .value(filter)
          .on_change(move |text: &str| filter.set(text.to_owned())),
      ),
    )
    .child(dynamic({
      let state = state.clone();
      move || match state.workspace_error.get() {
        Some(message) => view().px(px(6.0)).pb(px(6.0)).child(error_text(message)).into_element(),
        None => view().into_element(),
      }
    }))
    .child(
      scroll()
        .test_id("session-list")
        .focusable(true)
        .element_ref(&list_ref)
        .on_focus(move || focus_in_state.session_list_focused.set(true))
        .on_blur(move || focus_out_state.session_list_focused.set(false))
        .flex_1()
        .min_h(px(0.0))
        .child(dynamic({
          let state = state.clone();
          move || {
            let tabs = state.visible_tabs();
            // 过滤后一行不剩：占位提示与清空入口（GPUI 基线形态：横排一行，
            // 清空只动搜索框不碰会话）。空列表无需占位——关掉最后一个标签
            // 会自动开本地会话，窗口不会留成空的。
            if tabs.is_empty() {
              if state.filter.get().trim().is_empty() {
                return view().into_element();
              }
              let clear_state = state.clone();
              return view()
                .px(px(6.0))
                .py(px(10.0))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                  text("无匹配会话")
                    .text_size(ui_text(11.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
                )
                .child(text_action(
                  "清空搜索",
                  move || color(zhimaterm_ui::theme::tokens().accent),
                  move || clear_state.filter.set(String::new()),
                ))
                .into_element();
            }
            let order = Rc::new(tabs.iter().map(|tab| tab.id).collect::<Vec<_>>());
            let count = tabs.len();
            view()
              .flex_col()
              .px(px(6.0))
              .children(
                tabs
                  .into_iter()
                  .enumerate()
                  .map(|(index, tab)| session_row(state.clone(), tab, index, count, order.clone())),
              )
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

fn session_row(state: Rc<AppState>, tab: Rc<Tab>, index: usize, count: usize, order: Rc<Vec<usize>>) -> AnyElement {
  let selected = {
    let state = state.clone();
    let id = tab.id;
    move || state.active.get() == Some(id)
  };
  let click_state = state.clone();
  let close_state = state.clone();
  let menu_state = state.clone();
  let id = tab.id;
  let close_tab = tab.clone();
  let title_tab = tab.clone();
  let status_tab = tab.clone();
  let bell_tab = tab.clone();
  let tooltip_tab = tab.clone();
  let menu_tab = tab.clone();
  let selected_title = selected.clone();
  let grant_state = state.clone();
  let move_state = state.clone();
  let release_state = state.clone();
  let terminate_state = state.clone();
  let drag_order = order;
  let drag_id = id;
  let drag_index = index;
  let drag_count = count;
  let drag_over = move || {
    // 落点行高亮（GPUI 基线的 bg_drag）：拖拽目标与起点不同才提示。
    state
      .tab_drag
      .get()
      .is_some_and(|drag| drag.tab_id != drag_id && drag.target_index == drag_index)
  };
  // 被拖行的宽度：幻影在根部 overlay 没有父宽度约束，靠布局回调记下。
  let row_width = signal(0.0f32);
  let grant_width = row_width;
  row_surface(selected.clone(), move || click_state.activate(id))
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
        .rounded(px(5.0))
        .bg(move || {
          if drag_over() {
            color(zhimaterm_ui::theme::tokens().bg_drag)
          } else {
            AdaptiveColor::TRANSPARENT
          }
        })
        .pointer_events(PointerEvents::None),
    )
    // 右键锚定菜单（ADR-074 §3）：菜单状态挂 AppState，由应用根部 overlay
    // 画「遮罩 + 指针处菜单」。右键不切标签、不起拖拽；遮罩盖全窗，点遮罩
    // 只收菜单，Esc/开模态亦收。
    .on_context_menu({
      let menu_state = menu_state.clone();
      let menu_tab = menu_tab.clone();
      move |event: &ContextMenuEvent| {
        menu_state
          .sidebar_menu
          .set(Some((menu_tab.id, event.page_position.x.0, event.page_position.y.0)));
      }
    })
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
      if target == drag.target_index {
        return;
      }
      drag.target_index = target;
      move_state.tab_drag.set(Some(drag));
    })
    .on_responder_release(move |_event: &ResponderEvent| {
      if let Some(drag) = release_state
        .tab_drag
        .get_untracked()
        .filter(|drag| drag.tab_id == drag_id)
      {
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
    // 响铃在标题之前，仅图标（flex_none 不吃标题宽度）；🔔 是 emoji 字形，
    // 恒彩色、text_color 不生效（GPUI 基线同款）。
    .child(when(
      move || bell_tab.has_bell(),
      move || text("🔔").flex_none().text_size(ui_text(11.0)).into_element(),
    ))
    .child(
      // 行高恒为两行文本：块高固定、超出两行末行省略，单行在块内垂直居中
      view()
        .flex_1()
        .min_w(px(0.0))
        .h(px(32.0))
        .justify_center()
        .flex_col()
        .child(
          text(move || title_tab.title())
            .min_w(px(0.0))
            .number_of_lines(2)
            .text_size(ui_text(12.0))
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
    // 悬停出完整标题：截断的路径要能看全（GPUI 基线的行 tooltip）。
    .tooltip(text(move || tooltip_tab.title()))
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

/// 迷你曲线槽位：2 秒一拍 × 30 拍 = 最近 1 分钟（GPUI 基线，ADR-074 §6）。
const SPARKLINE_SLOTS: usize = 30;
const SPARKLINE_HEIGHT: f32 = 18.0;

/// 运行段的通用空态（GPUI 基线）：标题 + 说明两行，居中。
fn sidebar_empty(title: &str, note: &str) -> AnyElement {
  view()
    .flex_1()
    .h_full()
    .px(px(16.0))
    .flex_col()
    .child(empty_state_panel(title.to_owned(), note.to_owned()))
    .into_element()
}

/// 字节数/速率的展示统一走 `zhimaterm_base::format`（口径只在 base 维护）。
/// 占用率档位色：<60% 正常、<90% 偏高、其余告急（GPUI 基线）。
fn load_color(percent: f32) -> u32 {
  let tokens = zhimaterm_ui::theme::tokens();
  if percent < 60.0 {
    tokens.accent
  } else if percent < 90.0 {
    tokens.warn
  } else {
    tokens.danger_text
  }
}

/// 开方映射放大低占用区间的波动；绝对档位由颜色承载，高度只负责趋势。
fn sparkline_ratio(value: f32) -> f32 {
  (value / 100.0).sqrt().clamp(0.06, 1.0)
}

/// 占用率迷你图：固定 30 槽、通栏铺满；空槽只占位不上色。柱宽由 flex
/// 均分，侧栏缩放/字号变化时不会留下固定宽度造成的空白。
fn metric_sparkline(entry: &Rc<crate::state::SessionEntry>, mem: bool) -> AnyElement {
  let read = {
    let entry = entry.clone();
    move || {
      let _ = entry.monitor_history_rev.get();
      let history = if mem {
        entry.monitor_mem_history.borrow().clone()
      } else {
        entry.monitor_cpu_history.borrow().clone()
      };
      history.into_iter().collect::<Vec<f32>>()
    }
  };
  dynamic(move || {
    let history = read();
    let filled = history.len().min(SPARKLINE_SLOTS);
    let empty_slots = SPARKLINE_SLOTS - filled;
    let start = history.len() - filled;
    let mut row = view()
      .flex_row()
      .items_end()
      .gap(px(1.0))
      .h(px(SPARKLINE_HEIGHT))
      .w_full()
      .border_b_1()
      .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle));
    for slot in 0..SPARKLINE_SLOTS {
      if slot < empty_slots {
        row = row.child(view().flex_1().h(px(1.0)));
      } else {
        let value = history[start + slot - empty_slots];
        let height = sparkline_ratio(value) * SPARKLINE_HEIGHT;
        let fill = load_color(value);
        row = row.child(view().flex_1().h(px(height)).rounded(px(0.5)).bg(move || color(fill)));
      }
    }
    row.into_element()
  })
  .into_element()
}

fn run_panel(state: &Rc<AppState>) -> AnyElement {
  let Some(tab) = state.active_tab() else {
    return sidebar_empty("没有活动会话", "打开或切换一个会话后再看运行信息");
  };
  let Some(entry) = tab.focused_entry() else {
    return view().into_element();
  };
  if matches!(entry.kind, crate::state::SessionKind::Ssh { .. }) {
    return run_panel_ssh(state, entry);
  }
  #[cfg(windows)]
  if matches!(entry.kind, crate::state::SessionKind::Wsl { .. }) {
    return sidebar_empty("WSL 会话没有运行面板", "进程树在 Linux 子系统里，宿主侧枚举不到");
  }
  let rows = entry.probe_rows.get();
  let port_names: HashMap<u32, String> = rows.iter().map(|row| (row.pid, row.name.clone())).collect();
  let ports = entry.probe_ports.get();
  let ports_error = entry.probe_ports_error;
  let error = entry.probe_error;
  let selected = state.probe_selected;
  let mono_font = state.font_family;
  let total: u64 = rows.iter().filter_map(|row| row.rss_bytes).sum();
  let body = if let Some(message) = error.get() {
    view()
      .flex_1()
      .items_center()
      .justify_center()
      .p_3()
      .child(
        text(message)
          .text_size(ui_text(11.0))
          .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
      )
      .into_element()
  } else if rows.is_empty() {
    return sidebar_empty("进程探针准备中", "PTY 就绪后开始采样");
  } else {
    scroll()
      .w_full()
      .flex_1()
      .min_h(px(0.0))
      .child(
        view()
          .w_full()
          .flex_col()
          .children(rows.iter().cloned().map(|row| {
            let row_for_click = row.clone();
            let depth = row.depth;
            let pid = row.pid;
            let detail = row
              .command
              .clone()
              .or_else(|| row.exe_path.clone())
              .filter(|detail| detail != &row.name);
            let selected_row = state.probe_selected;
            view()
              .w_full()
              .flex_row()
              .items_center()
              .gap_2()
              .pl(px(10.0 + depth as f32 * TREE_INDENT))
              .pr(px(10.0))
              .py(px(2.0))
              .rounded(px(4.0))
              .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_hover)))
              .bg(move || {
                if selected_row.get().is_some_and(|selected| selected.pid == pid) {
                  color(zhimaterm_ui::theme::tokens().bg_hover)
                } else {
                  AdaptiveColor::TRANSPARENT
                }
              })
              .on_press(move || selected.set(Some(row_for_click.clone())))
              .when(depth > 0, |row| {
                row.child(
                  text("└")
                    .text_size(ui_text(10.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_dim)),
                )
              })
              .child(
                view()
                  .flex_1()
                  .min_w(px(0.0))
                  .flex_col()
                  .items_stretch()
                  .gap(px(1.0))
                  .child(
                    view()
                      .flex_row()
                      .items_center()
                      .gap_2()
                      .child(
                        text(row.name)
                          .flex_1()
                          .min_w(px(0.0))
                          .truncate()
                          .font_family(move || {
                            mono_font
                              .get()
                              .map(SharedString::from)
                              .unwrap_or_else(|| SharedString::from("monospace"))
                          })
                          .text_size(ui_text(11.0))
                          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
                      )
                      .child(
                        text(pid.to_string())
                          .text_size(ui_text(10.0))
                          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
                      )
                      .child(
                        text(row.rss_bytes.map(human_bytes).unwrap_or_default())
                          .text_size(ui_text(11.0))
                          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
                      ),
                  )
                  .children(detail.map(|detail| {
                    text(detail)
                      .truncate()
                      .font_family(move || {
                        mono_font
                          .get()
                          .map(SharedString::from)
                          .unwrap_or_else(|| SharedString::from("monospace"))
                      })
                      .text_size(ui_text(10.0))
                      .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                      .into_element()
                  })),
              )
              .into_element()
          }))
          .children((ports_error.get().is_some() || !ports.is_empty()).then(|| {
            view()
              .w_full()
              .p_2()
              .border_t_1()
              .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
              .gap_1()
              .flex_col()
              .child(section_label("监听端口"))
              .children(if let Some(reason) = ports_error.get() {
                vec![
                  text(format!("端口不可用：{reason}"))
                    .text_size(ui_text(10.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().warn))
                    .into_element(),
                ]
              } else {
                ports
                  .iter()
                  .map(|port| {
                    let name = port_names
                      .get(&port.pid)
                      .cloned()
                      .unwrap_or_else(|| "未知进程".to_owned());
                    let target = rows.iter().find(|row| row.pid == port.pid).cloned();
                    let pid = port.pid;
                    view()
                      .flex_row()
                      .items_center()
                      .gap_2()
                      .px_2()
                      .py(px(2.0))
                      .rounded(px(4.0))
                      .hover(|s| s.bg(move || color(zhimaterm_ui::theme::tokens().bg_hover)))
                      .on_press(move || selected.set(target.clone()))
                      .child(
                        text(port.port.to_string())
                          .text_size(ui_text(10.0))
                          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
                      )
                      .child(
                        text(port.addrs.join(", "))
                          .flex_1()
                          .min_w(px(0.0))
                          .truncate()
                          .text_size(ui_text(10.0))
                          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
                      )
                      .child(
                        text(format!("{name} · {pid}"))
                          .text_size(ui_text(10.0))
                          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
                      )
                      .into_element()
                  })
                  .collect()
              })
              .into_element()
          })),
      )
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
        .px(px(10.0))
        .py(px(8.0))
        .flex_row()
        .items_center()
        .gap_2()
        .border_b_1()
        .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
        .child(
          text("本地进程")
            .text_size(ui_text(12.0))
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
          .text_size(ui_text(11.0))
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
    .child(process_detail(state, entry))
    .into_element()
}

fn run_panel_ssh(state: &Rc<AppState>, entry: Rc<crate::state::SessionEntry>) -> AnyElement {
  let source = entry.source.clone();
  let status = entry.status.get();
  // 阻塞态用双行空态（GPUI 基线）：连接中与已结束不展示指标。
  if status.is_over() {
    return sidebar_empty("会话已结束", "运行信息随连接停止");
  }
  if matches!(status, crate::state::SessionStatus::Starting) {
    return sidebar_empty("连接中", "连接完成后开始接收监控样本");
  }
  let cwd = entry.cwd;
  let monitor = entry.monitor;
  let monitor_error = entry.monitor_error;
  let forward_rules = entry.forward_rules;
  let forward_agent_error = entry.forward_agent_error;
  let forward_open = entry.forward_open;
  let lang = entry.lang;
  let _ = state;
  // 身份行固定，监控/语言/转发进滚动区（与本地进程段同构）：长路径与多条
  // 转发规则不会把后段推出侧栏可视区。
  view()
    .p_3()
    .gap_3()
    .flex_col()
    .flex_1()
    .min_h(px(0.0))
    // 会话身份行：accent 圆点 + 来源（GPUI 基线的监控页首行）。
    .child(
      view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
          view()
            .flex_none()
            .size(px(6.0))
            .rounded(px(3.0))
            .bg(move || color(zhimaterm_ui::theme::tokens().accent)),
        )
        .child(
          text(move || source.clone())
            .flex_1()
            .min_w(px(0.0))
            .truncate()
            .text_size(ui_text(11.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
        ),
    )
    .child(
      scroll().flex_1().min_h(px(0.0)).child(
        view()
          .w_full()
          .flex_col()
          .gap_3()
          .child(info_row("目录", move || {
            cwd
              .get()
              .map(|path| path.display().to_string())
              .unwrap_or_else(|| "—".to_owned())
          }))
          .child(dynamic(move || {
            if let Some(sample) = monitor.get() {
              view()
                .gap_2()
                .flex_col()
                .child(percent_block(&entry, "CPU", Some(sample.cpu_percent), None, false))
                .child(percent_block(
                  &entry,
                  "MEM",
                  sample.mem_percent(),
                  sample.mem.map(|(used, _)| human_bytes(used)),
                  true,
                ))
                .child(usage_row("DISK", sample.disk))
                .child(rate_row(sample.rx_bytes_per_sec, sample.tx_bytes_per_sec))
                .into_element()
            } else if let Some(error) = monitor_error.get() {
              // 监控通道不可用：终端仍然可用，只在这里说明原因（GPUI 基线形态）。
              view()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(4.0))
                .flex_col()
                .child(
                  text("远端监控不可用")
                    .text_size(ui_text(12.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().warn)),
                )
                .child(
                  text(error)
                    .text_size(ui_text(11.0))
                    .text_center()
                    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_faint)),
                )
                .into_element()
            } else {
              view().flex_1().into_element()
            }
          }))
          .children(lang.get().map(|lang| {
            view()
              .flex_row()
              .items_center()
              .gap_2()
              .child(view().size(px(6.0)).rounded(px(3.0)).bg(move || {
                if lang.applied {
                  color(zhimaterm_ui::theme::tokens().success)
                } else {
                  color(zhimaterm_ui::theme::tokens().danger)
                }
              }))
              .child(info_row("LANG", move || {
                format!("{} {}", lang.lang, if lang.applied { "已生效" } else { "未生效" })
              }))
              .into_element()
          }))
          .child(dynamic(move || {
            let rows = forward_rules.get();
            let agent_error = forward_agent_error.get();
            if rows.is_empty() && agent_error.is_none() {
              return view().into_element();
            }
            view()
              .gap_2()
              .flex_col()
              .child(
                view()
                  .flex_row()
                  .items_center()
                  .gap_2()
                  .child(section_label("端口转发"))
                  .child(view().flex_1())
                  .child(secondary_button("打开", move || {
                    forward_open.update(|open| *open = !*open)
                  })),
              )
              .children(agent_error.map(|reason| {
                text(format!("agent 转发失败：{reason}"))
                  .text_size(ui_text(10.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text))
                  .into_element()
              }))
              .children(rows.into_iter().map(|view| {
                let state = if let Some(reason) = view.failed {
                  format!("失败：{reason}")
                } else if view.closed {
                  "已关闭".to_owned()
                } else if let Some(port) = view.listening {
                  if view.active > 0 {
                    format!("监听 {port} · {} 个连接", view.active)
                  } else {
                    format!("监听 {port}")
                  }
                } else {
                  "等待监听".to_owned()
                };
                text(format!("{} · {state}", view.rule.label()))
                  .text_size(ui_text(10.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                  .into_element()
              }))
              .into_element()
          })),
      ),
    )
    .into_element()
}

/// 一项占用率：数值一行（档位色 + 可选占用文本），曲线另起一行通栏。
fn percent_block(
  entry: &Rc<crate::state::SessionEntry>,
  name: &'static str,
  percent: Option<f32>,
  usage: Option<String>,
  mem: bool,
) -> AnyElement {
  let (value, fill) = match percent {
    Some(percent) => (format!("{}%", percent.round()), load_color(percent)),
    None => ("—".to_owned(), zhimaterm_ui::theme::tokens().fg_faint),
  };
  view()
    .flex_col()
    .gap(px(4.0))
    .child(
      view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(run_label(name))
        .child(
          text(value)
            .flex_none()
            .min_w(px(38.0))
            .text_size(ui_text(12.0))
            .text_color(move || color(fill)),
        )
        .children(usage.as_ref().map(|usage| {
          text(usage.clone())
            .flex_1()
            .min_w(px(0.0))
            .truncate()
            .text_size(ui_text(10.0))
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg_faint))
            .into_element()
        }))
        .children(usage.is_none().then(|| view().flex_1().into_element())),
    )
    .child(metric_sparkline(entry, mem))
    .into_element()
}

fn usage_row(name: &'static str, usage: Option<(u64, u64)>) -> AnyElement {
  let text_value = match usage {
    Some((used, total)) => format!("{}/{}", human_bytes(used), human_bytes(total)),
    None => "—".to_owned(),
  };
  view()
    .flex_row()
    .items_center()
    .gap(px(6.0))
    .child(run_label(name))
    .child(
      text(text_value)
        .text_size(ui_text(11.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
    )
    .into_element()
}

fn rate_row(rx: f64, tx: f64) -> AnyElement {
  view()
    .flex_row()
    .items_center()
    .gap(px(6.0))
    .child(run_label("NET"))
    .child(
      text(format!("↓ {}  ↑ {}", human_rate(rx), human_rate(tx)))
        .text_size(ui_text(11.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_value)),
    )
    .into_element()
}

/// 运行段的指标标签：宽度随界面字号缩放且永不断行（MEM/DISK 这类三四个
/// 字母在大字号下不能折行）。
fn run_label(name: &'static str) -> impl IntoElement {
  text(name)
    .flex_none()
    .w(px(34.0))
    .text_size(ui_text(11.0))
    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
}

fn process_detail(state: &Rc<AppState>, entry: Rc<crate::state::SessionEntry>) -> AnyElement {
  let Some(row) = state.probe_selected.get() else {
    return view().into_element();
  };
  let close_state = state.clone();
  let close_button_state = state.clone();
  let pid = row.pid;
  let exe_path = row.exe_path.clone();
  nsh_core::element::overlay()
    .inset_0()
    .child(
      view()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_0()
        .on_press(move || close_state.probe_selected.set(None)),
    )
    .child(
      view()
        .absolute()
        .left(px(8.0))
        .top(px(80.0))
        .w(px(280.0))
        .max_w(Percentage(94.0))
        .max_h(Percentage(80.0))
        .flex_col()
        .rounded(px(8.0))
        .border_1()
        .border_color(move || color(zhimaterm_ui::theme::tokens().border_default))
        .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
        .child(
          view()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
            .child(
              text(row.name.clone())
                .text_size(ui_text(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
            ),
        )
        .child(
          view()
            .p_3()
            .gap_2()
            .flex_col()
            .child(detail_row("进程 ID", row.pid.to_string()))
            .child(detail_row("父进程 ID", row.ppid.to_string()))
            .child(detail_row(
              "驻留内存",
              row.rss_bytes.map(human_bytes).unwrap_or_else(|| "—".to_owned()),
            ))
            .child(detail_row(
              "可执行路径",
              row.exe_path.clone().unwrap_or_else(|| "—".to_owned()),
            ))
            .child(detail_row(
              "启动命令",
              row.command.clone().unwrap_or_else(|| "—".to_owned()),
            )),
        )
        .child(
          view()
            .px_3()
            .py_2()
            .gap_2()
            .flex_row()
            .items_center()
            .border_t_1()
            .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
            .children(if row.depth == 0 {
              Some(
                text("会话 shell 自身不能结束")
                  .text_size(ui_text(10.0))
                  .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                  .into_element(),
              )
            } else {
              Some(dynamic({
                let confirm_state = state.clone();
                let confirm_entry = entry.clone();
                let entry_id = entry.id;
                move || {
                  let confirming = confirm_state
                    .probe_kill_confirm
                    .get()
                    .is_some_and(|(id, pending, _)| id == entry_id && pending == pid);
                  if confirming {
                    view()
                      .flex_row()
                      .items_center()
                      .gap_1()
                      .child(
                        text("确认结束该进程？")
                          .text_size(ui_text(10.0))
                          .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text)),
                      )
                      .child(danger_button("结束", {
                        let kill_state = confirm_state.clone();
                        let kill_entry = confirm_entry.clone();
                        let exe_path = exe_path.clone();
                        move || {
                          let current = kill_entry.probe_rows.get();
                          let still_there = current.iter().any(|row| row.pid == pid);
                          if !still_there {
                            kill_state.probe_kill_confirm.set(None);
                            kill_state.probe_selected.set(None);
                            kill_state.set_toast("进程已退出");
                            return;
                          }
                          match kill_entry.kill_probe_process(pid, exe_path.as_deref()) {
                            Ok(()) => {
                              kill_state.probe_kill_confirm.set(None);
                              kill_state.set_toast("已发送结束信号，等待进程退出…");
                            }
                            Err(message) => kill_state.set_toast(message),
                          }
                        }
                      }))
                      .child(secondary_button("取消", {
                        let cancel_state = confirm_state.clone();
                        move || cancel_state.probe_kill_confirm.set(None)
                      }))
                      .into_element()
                  } else {
                    let request_state = confirm_state.clone();
                    let exe_path = exe_path.clone();
                    danger_button("结束进程", move || {
                      request_state
                        .probe_kill_confirm
                        .set(Some((entry_id, pid, exe_path.clone())));
                    })
                    .into_element()
                  }
                }
              }))
            })
            .child(secondary_button("关闭", move || {
              close_button_state.probe_selected.set(None)
            })),
        ),
    )
    .into_element()
}

fn detail_row(label: &'static str, value: String) -> AnyElement {
  view()
    .gap_1()
    .flex_col()
    .child(
      text(label)
        .text_size(ui_text(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .child(
      text(value)
        .text_size(ui_text(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
    )
    .into_element()
}

fn sftp_panel() -> AnyElement {
  SftpBrowser::new().into_element()
}

struct SftpBrowser {
  state: Rc<AppState>,
  path: Signal<PathBuf>,
  resolved: Signal<bool>,
  rows: Signal<Vec<RemoteRow>>,
  error: Signal<Option<String>>,
  loading: Signal<bool>,
  refresh: Signal<u64>,
  transfers: Signal<Vec<crate::state::PendingTransfer>>,
  /// 键盘选中的行下标（ADR-061 §2）：↑↓ 移动，点击不设选中。
  selected: Signal<Option<usize>>,
  /// 列表容器是否持焦：键表只在持焦时挂载。
  list_focused: Signal<bool>,
  /// 每行的元素句柄：键盘选中后把该行滚入视口（按重建批次重建）。
  row_refs: Rc<RefCell<Vec<ElementRef>>>,
  list_ref: ElementRef,
}

impl SftpBrowser {
  fn new() -> Self {
    let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
    let entry_id = state.active_entry().map(|entry| entry.id).unwrap_or(0);
    let view = state.sftp_view(entry_id);
    let path = view.path;
    let resolved = view.resolved;
    let rows = view.rows;
    let error = view.error;
    let loading = view.loading;
    let refresh = view.refresh;
    let transfers = view.transfers;
    let selected = view.selected;
    let load_rev = view.load_rev;
    let list_focused = signal(false);
    let list_ref = element_ref();
    let row_refs: Rc<RefCell<Vec<ElementRef>>> = Rc::new(RefCell::new(Vec::new()));
    state.sftp_list_ref.replace(Some(list_ref));
    {
      let cleanup_state = state.clone();
      cleanup(move || {
        cleanup_state.sftp_list_ref.borrow_mut().take();
      });
    }
    // 切目录即清键盘选中：选中是行下标，列表换内容后不再有意义。
    {
      let clear_selected = selected;
      let clear_path = path;
      effect(move || {
        let _ = clear_path.get();
        if clear_selected.get_untracked().is_some() {
          clear_selected.set(None);
        }
      });
    }
    // 键盘选中变化后把选中行滚入视口：reveal 由键盘处理器显式调用（ADR-074）。
    // 不能挂在 selected 信号上——右键菜单也会置选中（仅高亮），若走信号会
    // 把已可见的行强行滚到视口顶（RevealOptions 默认 Start 对齐）。
    let handle = {
      let state = state.clone();
      move || {
        state.entry_by_id(entry_id).and_then(|entry| {
          entry.sftp_ready.get();
          entry.sftp()
        })
      }
    };
    effect({
      move || {
        let Some(sftp) = handle() else {
          rows.set(Vec::new());
          resolved.set(false);
          return;
        };
        let _ = refresh.get();
        if !resolved.get() {
          loading.set(true);
          // 代号读取不跟踪（ADR-074）：本 effect 内对 load_rev 读后写会形成
          // 自反馈——写入触发重跑、重跑再递增，无限重跑并刷爆 realpath
          // 任务，且代号被推高后真实响应永远被当迟到丢弃。它只用于比对
          // 迟到响应，不能建立响应式依赖；写入未跟踪信号不会触发重跑。
          let request = load_rev.get_untracked() + 1;
          load_rev.set(request);
          spawn({
            let path = path;
            let resolved = resolved;
            let rows = rows;
            let error = error;
            let loading = loading;
            let load_rev = load_rev;
            let sftp = sftp.clone();
            async move {
              match sftp.realpath(".").await {
                Ok(home) => {
                  if load_rev.get() == request {
                    path.set(home);
                    resolved.set(true);
                  }
                }
                Err(message) => error.set(Some(message)),
              }
              loading.set(false);
              if load_rev.get() == request {
                load_remote(sftp, path.get(), rows, error, loading, load_rev);
              }
            }
          });
          return;
        }
        load_remote(sftp, path.get(), rows, error, loading, load_rev);
      }
    });
    Self {
      state,
      path,
      resolved,
      rows,
      error,
      loading,
      refresh,
      transfers,
      selected,
      list_focused,
      row_refs,
      list_ref,
    }
  }

  fn render(&self) -> impl IntoElement {
    let path = self.path;
    let rows = self.rows;
    let error = self.error;
    let loading = self.loading;
    let resolved = self.resolved;
    let transfers = self.transfers;
    let selected = self.selected;
    let row_refs = self.row_refs.clone();
    let list_focused = self.list_focused;
    let list_ref = self.list_ref;
    let keys_state = self.state.clone();
    let keys_rows = self.rows;
    let keys_selected = self.selected;
    let keys_path = self.path;
    let keys_refs = self.row_refs.clone();
    let keys_entry = self.state.active_entry().map(|entry| entry.id).unwrap_or(0);
    let list_focus_in = list_focused;
    let list_focus_out = list_focused;
    let state = self.state.clone();
    let up_path = path;
    let refresh = self.refresh;
    let upload_state = self.state.clone();
    let upload_path = path;
    let upload_error = error;
    let folder_state = self.state.clone();
    let folder_path = path;
    let folder_transfers = transfers;
    view()
      .h_full()
      .p_2()
      .gap_2()
      .flex_col()
      .child(
        view()
          .flex_row()
          .items_center()
          .gap_1()
          .child(icon_svg(icons::ARROW_UP, "上级目录", move || {
            let current = up_path.get();
            if let Some(parent) = current.parent() {
              up_path.set(parent.to_path_buf());
            }
          }))
          .child(
            text(move || path.get().display().to_string())
              .flex_1()
              .number_of_lines(1)
              .text_size(ui_text(10.0))
              .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
          )
          .child(icon_svg(icons::REFRESH, "刷新目录", move || {
            refresh.update(|tick| *tick += 1)
          }))
          .child(icon_svg(icons::HISTORY, "操作记录", {
            let state = self.state.clone();
            move || {
              if let Some(entry) = state.active_entry() {
                state.modal.set(crate::state::Modal::History(entry.id));
              }
            }
          }))
          .child(icon_svg(icons::PLUS, "新建文件夹", {
            let mkdir_state = state.clone();
            move || {
              mkdir_state
                .modal
                .set(crate::state::Modal::SftpMkdir { entry: keys_entry });
            }
          }))
          .child(icon_svg(icons::UPLOAD, "上传文件", move || {
            let Some(sftp) = upload_state.active_entry().and_then(|entry| {
              entry.sftp_ready.get();
              entry.sftp()
            }) else {
              return;
            };
            let directory = upload_path.get();
            let picked = pick_paths(OpenDialog::files().multiple(true));
            spawn(async move {
              match picked.await {
                Ok(Some(paths)) => {
                  for local in paths {
                    let Some(name) = local.file_name().map(|name| name.to_string_lossy().into_owned()) else {
                      continue;
                    };
                    let remote = zhimaterm_session::sftp::remote_join(&directory, &name);
                    enqueue_upload(sftp.clone(), local, remote, false, transfers).await;
                  }
                }
                Ok(None) => {}
                Err(message) => upload_error.set(Some(message)),
              }
            });
          }))
          .child(icon_svg(icons::FOLDER_UP, "上传文件夹", move || {
            let Some(sftp) = folder_state.active_entry().and_then(|entry| {
              entry.sftp_ready.get();
              entry.sftp()
            }) else {
              return;
            };
            let directory = folder_path.get();
            let picked = pick_paths(OpenDialog::folders().multiple(false));
            spawn(async move {
              match picked.await {
                Ok(Some(paths)) => {
                  for local in paths {
                    let Some(name) = local.file_name().map(|name| name.to_string_lossy().into_owned()) else {
                      continue;
                    };
                    let remote = zhimaterm_session::sftp::remote_join(&directory, &name);
                    enqueue_upload(sftp.clone(), local, remote, true, folder_transfers).await;
                  }
                }
                Ok(None) => {}
                Err(message) => upload_error.set(Some(message)),
              }
            });
          })),
      )
      .child(
        view()
          .test_id("sftp-list")
          .focusable(true)
          .element_ref(&list_ref)
          .on_focus({
            let focus_in = list_focus_in;
            move || focus_in.set(true)
          })
          .on_blur({
            let focus_out = list_focus_out;
            move || focus_out.set(false)
          })
          .flex_1()
          .min_h(px(0.0))
          .flex_col()
          .child(dynamic(move || {
            let _ = refresh.get();
            if !resolved.get() {
              // 空态三态（GPUI 基线，ADR-067 §2）：按会话类型与连接状态区分。
              let ssh = state
                .active_entry()
                .is_some_and(|entry| matches!(entry.kind, crate::state::SessionKind::Ssh { .. }));
              let over = state.active_entry().is_some_and(|entry| entry.status.get().is_over());
              return if ssh && over {
                sidebar_empty("SFTP 已关闭", "会话已结束")
              } else if ssh {
                sidebar_empty("SFTP 尚未就绪", "连接建立后显示远端文件")
              } else {
                sidebar_empty("当前会话没有 SFTP", "SFTP 只随 SSH 会话提供")
              };
            }
            if loading.get() {
              return view()
                .p_2()
                .child(
                  text("读取中…")
                    .text_size(ui_text(11.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
                )
                .into_element();
            }
            if let Some(error) = error.get() {
              return view().p_2().child(error_text(error)).into_element();
            }
            let rows = rows.get();
            if rows.is_empty() && !loading.get() {
              return view()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                  text("（空目录）")
                    .text_size(ui_text(10.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
                )
                .into_element();
            }
            scroll()
              .flex_1()
              .min_h(px(0.0))
              .child(
                view()
                  .flex_col()
                  .gap_1()
                  .children(rows.into_iter().enumerate().map(|(index, row)| {
                    let is_dir = row.is_dir;
                    let target = row.path.clone();
                    let row_ref = element_ref();
                    row_refs.borrow_mut().push(row_ref);
                    let entry = compact_row(
                      move || selected.get() == Some(index),
                      move || {
                        if is_dir {
                          path.set(target.clone());
                        }
                      },
                    )
                    .element_ref(&row_ref)
                    // 条目右键菜单（ADR-023）：下载/重命名/—/删除，作用于右键
                    // 选中的条目；右键先置键盘选中。确认链路与操作按钮同源
                    // （ADR-002）。
                    .on_context_menu({
                      let menu_row = row.clone();
                      let menu_selected = selected;
                      let menu_transfers = transfers;
                      let menu_error = error;
                      let menu_entry = state.active_entry().map(|entry| entry.id).unwrap_or(0);
                      let menu_modal = state.modal;
                      move |event: &ContextMenuEvent| {
                        menu_selected.set(Some(index));
                        let row = menu_row.clone();
                        let download = {
                          let row = row.clone();
                          let transfers = menu_transfers;
                          let error = menu_error;
                          MenuItem::new("下载").on_select(move || {
                            let remote = row.path.clone();
                            let name = row.name.clone();
                            // 文件走「存储为」，目录选目标父目录后整棵下载
                            // （GPUI 基线：一个入口按条目类型分派）。
                            if row.is_dir {
                              let picked = pick_paths(OpenDialog::folders().multiple(false));
                              spawn(async move {
                                match picked.await {
                                  Ok(Some(parents)) => {
                                    for parent in parents {
                                      let local = parent.join(&name);
                                      enqueue_download(remote.clone(), local, true, transfers);
                                    }
                                  }
                                  Ok(None) => {}
                                  Err(message) => error.set(Some(message)),
                                }
                              });
                            } else {
                              let picked = pick_save_path(SaveDialog::new().file_name(name));
                              spawn(async move {
                                match picked.await {
                                  Ok(Some(local)) => enqueue_download(remote, local, false, transfers),
                                  Ok(None) => {}
                                  Err(message) => error.set(Some(message)),
                                }
                              });
                            }
                          })
                        };
                        let rename = {
                          let row = row.clone();
                          let modal = menu_modal;
                          let entry = menu_entry;
                          MenuItem::new("重命名").on_select(move || {
                            modal.set(Modal::SftpRename {
                              entry,
                              row: row.clone(),
                            });
                          })
                        };
                        let remove = {
                          let row = row.clone();
                          let modal = menu_modal;
                          let entry = menu_entry;
                          MenuItem::new("删除").on_select(move || {
                            modal.set(Modal::SftpDelete {
                              entry,
                              row: row.clone(),
                            });
                          })
                        };
                        // 删除是销毁性动作：分隔线隔开，误触代价与上面两项
                        // 不对称（GPUI 基线同款分组）。
                        let items = vec![download, rename, MenuItem::separator(), remove];
                        let _answer = popup_menu_at(items, event.page_position);
                      }
                    })
                    .child(if row.is_dir {
                      text("▸")
                        .text_size(ui_text(11.0))
                        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                        .into_element()
                    } else if row.is_symlink {
                      // 符号链接指向别处：行首用「拐角箭头」小图标（GPUI
                      // 基线的 ⇱ 换 SVG，currentColor 随主题）。
                      svg(ImageSrc::svg_markup(icons::SYMLINK))
                        .size(px(10.0))
                        .pointer_events(PointerEvents::None)
                        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                        .into_element()
                    } else {
                      text("·")
                        .text_size(ui_text(11.0))
                        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                        .into_element()
                    })
                    .child({
                      // compact_row 选中底是 bg_accent：文件名跟选中态走
                      // readable_on，避免深字叠亮底。
                      let selected_name = move || selected.get() == Some(index);
                      text(row.name.clone())
                        .flex_1()
                        .number_of_lines(1)
                        .text_size(ui_text(11.0))
                        .text_color(move || {
                          if selected_name() {
                            color(zhimaterm_base::theme::readable_on(
                              zhimaterm_ui::theme::tokens().bg_accent,
                            ))
                          } else {
                            color(zhimaterm_ui::theme::tokens().fg)
                          }
                        })
                    })
                    .child(
                      text(row.size.map(file_size).unwrap_or_default())
                        .text_size(ui_text(10.0))
                        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_dim)),
                    );
                    // 操作（下载/重命名/删除）归条目右键菜单（ADR-023）：
                    // 行内不再重复放置按钮，行保持「图标 + 名称 + 大小」。
                    entry.into_element()
                  })),
              )
              .into_element()
          }))
          // 列表持焦时才挂键盘接管表：↑↓ 选中、Enter/→ 进目录、Backspace/←
          // 上级、Delete 走删除确认、Esc 切回会话段并把焦点还给终端
          // （ADR-061 §2）。分支随段切换重建，绑定随 owner 卸载。
          .child(when(
            {
              let when_state = keys_state.clone();
              let when_focused = list_focused;
              move || when_focused.get() && when_state.modal.get().is_none()
            },
            move || {
              sftp_list_keys(
                keys_state.clone(),
                keys_rows,
                keys_selected,
                keys_path,
                keys_entry,
                keys_refs.clone(),
              )
            },
          )),
      )
      .child(dynamic({
        let state = self.state.clone();
        let error = self.error;
        let refresh = self.refresh;
        move || {
          let Some(pending) = transfers.get().first().cloned() else {
            return view().into_element();
          };
          let confirm_state = state.clone();
          let confirm_pending = pending.clone();
          view()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded(px(5.0))
            .border_1()
            // 表面卡不是控件：描边走 default 档（border_control 是控件描边）。
            .border_color(move || color(zhimaterm_ui::theme::tokens().border_default))
            .bg(move || color(zhimaterm_ui::theme::tokens().bg_row))
            .child(
              text(pending.message())
                .text_size(ui_text(10.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
            )
            .child(
              view()
                .flex_row()
                .gap_1()
                .child(secondary_button("取消", {
                  move || {
                    transfers.update(|queue| {
                      queue.remove(0);
                    })
                  }
                }))
                .child(primary_button("开始传输", move || {
                  let Some(sftp) = confirm_state.active_entry().and_then(|entry| {
                    entry.sftp_ready.get();
                    entry.sftp()
                  }) else {
                    return;
                  };
                  let pending = confirm_pending.clone();
                  spawn(async move {
                    let result = if pending.upload {
                      if pending.tree {
                        sftp.start_upload_tree(pending.local, pending.remote).await.map(|_| ())
                      } else {
                        sftp
                          .start_upload(pending.local, pending.remote, pending.overwrite)
                          .await
                          .map(|_| ())
                      }
                    } else if pending.tree {
                      sftp
                        .start_download_tree(pending.remote, pending.local, pending.overwrite)
                        .await
                        .map(|_| ())
                    } else {
                      sftp
                        .start_download(pending.remote, pending.local, pending.overwrite)
                        .await
                        .map(|_| ())
                    };
                    match result {
                      Ok(()) => transfers.update(|queue| {
                        queue.remove(0);
                      }),
                      Err(message) => error.set(Some(message)),
                    }
                    refresh.update(|tick| *tick += 1);
                  });
                })),
            )
            .into_element()
        }
      }))
      .child(dynamic({
        let state = self.state.clone();
        move || {
          let entry = state.active_entry();
          let progress = entry
            .as_ref()
            .map(|entry| entry.sftp_progress.get())
            .unwrap_or_default();
          let tasks = entry.as_ref().map(|entry| entry.sftp_tasks.get()).unwrap_or_default();
          view()
            .flex_col()
            .gap_1()
            .children(progress.into_iter().map(|row| {
              let cancel_state = state.clone();
              let label = match row.total {
                Some(total) if total > 0 => format!(
                  "传输中 {} / {} · {}",
                  file_size(row.done),
                  file_size(total),
                  row.current.unwrap_or_default()
                ),
                _ => format!("传输中 {} · {}", file_size(row.done), row.current.unwrap_or_default()),
              };
              view()
                .flex_row()
                .items_center()
                .gap_1()
                .child(
                  text(label)
                    .flex_1()
                    .text_size(ui_text(10.0))
                    .text_color(move || color(zhimaterm_ui::theme::tokens().accent)),
                )
                .child(header_icon_svg(icons::CLOSE, "取消传输", move || {
                  if let Some(entry) = cancel_state.active_entry()
                    && let Some(sftp) = entry.sftp()
                  {
                    sftp.cancel_task(row.task);
                  }
                }))
                .into_element()
            }))
            .children(tasks.into_iter().rev().take(5).map(|task| {
              text(task)
                .text_size(ui_text(10.0))
                .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted))
                .into_element()
            }))
            .into_element()
        }
      }))
      .into_element()
  }
}

impl IntoElement for SftpBrowser {
  fn into_element(self) -> AnyElement {
    self.render().into_element()
  }
}

async fn enqueue_upload(
  sftp: zhimaterm_session::sftp::SftpHandle,
  local: PathBuf,
  remote: PathBuf,
  tree: bool,
  transfers: Signal<Vec<crate::state::PendingTransfer>>,
) {
  // 探测到远端已存在才标覆盖；stat 失败按不存在处理，真正的错误由传输
  // 开始时的显式失败呈现，不把一次探测失败变成覆盖确认。
  let overwrite = !tree && sftp.stat(remote.clone()).await.is_ok();
  transfers.update(|queue| {
    queue.push(crate::state::PendingTransfer {
      upload: true,
      local,
      remote,
      tree,
      overwrite,
    })
  });
}

fn enqueue_download(
  remote: PathBuf,
  local: PathBuf,
  tree: bool,
  transfers: Signal<Vec<crate::state::PendingTransfer>>,
) {
  let overwrite = local.exists();
  transfers.update(|queue| {
    queue.push(crate::state::PendingTransfer {
      upload: false,
      local,
      remote,
      tree,
      overwrite,
    })
  });
}

fn load_remote(
  sftp: zhimaterm_session::sftp::SftpHandle,
  path: PathBuf,
  rows: Signal<Vec<RemoteRow>>,
  error: Signal<Option<String>>,
  loading: Signal<bool>,
  load_rev: Signal<u64>,
) {
  loading.set(true);
  // 同上：代号读取不跟踪。本函数会被列示 effect 同步调用——若在此建立
  // 跟踪，写入会反过来触发 effect 无限重跑（ADR-074）。
  let request = load_rev.get_untracked() + 1;
  load_rev.set(request);
  spawn(async move {
    match sftp.list(path).await {
      Ok(mut entries) if load_rev.get() == request => {
        entries.sort_by(|a, b| {
          let a_dir = a.file_type == zhimaterm_session::sftp::RemoteFileType::Dir;
          let b_dir = b.file_type == zhimaterm_session::sftp::RemoteFileType::Dir;
          b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        rows.set(
          entries
            .into_iter()
            .filter(|entry| entry.name != "." && entry.name != "..")
            .map(row_of)
            .collect(),
        );
        error.set(None);
      }
      Ok(_) => {}
      Err(message) => {
        if load_rev.get() == request {
          error.set(Some(message));
        }
      }
    }
    loading.set(false);
  });
}

fn row_of(entry: RemoteEntry) -> RemoteRow {
  RemoteRow {
    name: entry.name,
    path: entry.path,
    is_dir: entry.file_type == zhimaterm_session::sftp::RemoteFileType::Dir,
    is_symlink: entry.file_type == zhimaterm_session::sftp::RemoteFileType::Symlink,
    size: entry.size,
  }
}

fn info_row(label: &'static str, value: impl Fn() -> String + Clone + 'static) -> impl IntoElement {
  let value_text = value.clone();
  view()
    .flex_row()
    .gap_2()
    .items_start()
    .child(
      text(label)
        .w(px(64.0))
        .flex_none()
        .text_size(ui_text(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_muted)),
    )
    .child(
      text(value_text)
        .flex_1()
        .min_w(px(0.0))
        .truncate()
        .text_size(ui_text(10.0))
        .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
    )
}

/// SFTP 文件列表键表消费的键（ADR-061 §2）。
#[derive(Clone, Copy, PartialEq)]
enum SftpKey {
  Up,
  Down,
  Home,
  End,
  Open,
  Parent,
  Delete,
  Escape,
}

/// 列表持焦时的键盘接管：与终端/会话列表同一模式（分支 owner 卸载即撤）。
fn sftp_list_keys(
  state: Rc<AppState>,
  rows: Signal<Vec<RemoteRow>>,
  selected: Signal<Option<usize>>,
  path: Signal<PathBuf>,
  entry: usize,
  row_refs: Rc<RefCell<Vec<ElementRef>>>,
) -> impl IntoElement {
  // 键盘选中后把该行滚入视口：Nearest 只在行不可见时才滚（GPUI 的
  // scroll_to_item 语义），Start 会把可见行也硬拽到视口顶。
  fn reveal_selected(row_refs: &Rc<RefCell<Vec<ElementRef>>>, selected: Signal<Option<usize>>) {
    let Some(index) = selected.get_untracked() else {
      return;
    };
    if let Some(reveal_ref) = row_refs.borrow().get(index) {
      // non_exhaustive：不能结构体字面量构造，改默认值后设对齐。
      let mut options = nsh_core::RevealOptions::default();
      options.vertical = nsh_core::ScrollAlignment::Nearest;
      reveal_ref.reveal(options);
    }
  }
  for (stroke, repeat, action) in [
    ("up", true, SftpKey::Up),
    ("down", true, SftpKey::Down),
    ("home", false, SftpKey::Home),
    ("end", false, SftpKey::End),
    ("enter", false, SftpKey::Open),
    ("right", false, SftpKey::Open),
    ("backspace", false, SftpKey::Parent),
    ("left", false, SftpKey::Parent),
    ("delete", false, SftpKey::Delete),
    ("esc", false, SftpKey::Escape),
  ] {
    let handler_state = state.clone();
    let handler_rows = rows;
    let handler_selected = selected;
    let handler_path = path;
    let handler_entry = entry;
    let handler_refs = row_refs.clone();
    on_key_with(
      stroke,
      nsh_core::element::KeyOptions {
        when: nsh_core::keymap::When::Always,
        repeat,
        over_focused: nsh_core::keymap::OverFocused::Always,
        ..Default::default()
      },
      move |_| match action {
        SftpKey::Up => {
          handler_selected.update(|sel| *sel = sftp_next_selection(*sel, handler_rows.get().len(), -1));
          reveal_selected(&handler_refs, handler_selected);
        }
        SftpKey::Down => {
          handler_selected.update(|sel| *sel = sftp_next_selection(*sel, handler_rows.get().len(), 1));
          reveal_selected(&handler_refs, handler_selected);
        }
        SftpKey::Home => {
          let len = handler_rows.get().len();
          if len > 0 {
            handler_selected.set(Some(0));
            reveal_selected(&handler_refs, handler_selected);
          }
        }
        SftpKey::End => {
          let len = handler_rows.get().len();
          if len > 0 {
            handler_selected.set(Some(len - 1));
            reveal_selected(&handler_refs, handler_selected);
          }
        }
        // Enter/→ 在目录上进入目录（文件上无动作，与双击一致）。
        SftpKey::Open => {
          let index = handler_selected.get();
          let row = index.and_then(|index| handler_rows.get().into_iter().nth(index));
          if let Some(row) = row.filter(|row| row.is_dir) {
            handler_selected.set(None);
            handler_path.set(row.path);
          }
        }
        // Backspace/← 返回上级：与「↑」按钮同一路径。
        SftpKey::Parent => {
          let current = handler_path.get();
          if let Some(parent) = current.parent() {
            handler_selected.set(None);
            handler_path.set(parent.to_path_buf());
          }
        }
        // Delete 走删除确认模态（ADR-002），不直接删。
        SftpKey::Delete => {
          let index = handler_selected.get();
          let row = index.and_then(|index| handler_rows.get().into_iter().nth(index));
          if let Some(row) = row {
            handler_state.modal.set(Modal::SftpDelete {
              entry: handler_entry,
              row,
            });
          }
        }
        // Esc 是出口：切回会话段并把焦点还给聚焦格终端。
        SftpKey::Escape => {
          handler_state.set_sidebar(SidebarSegment::Sessions);
          handler_state.focus_active_terminal();
        }
      },
    );
  }
  view()
}

/// 键盘选择的下一项：无选中时按方向落到首/尾，有选中时在两端夹住
/// （GPUI sftp_panel 同款）。纯函数，单测守住边界。
fn sftp_next_selection(current: Option<usize>, len: usize, delta: isize) -> Option<usize> {
  if len == 0 {
    return None;
  }
  Some(match current {
    Some(index) => (index as isize + delta).clamp(0, len as isize - 1) as usize,
    None if delta < 0 => len - 1,
    None => 0,
  })
}

#[cfg(test)]
mod tests {
  use super::{drag_target_index, sftp_next_selection, sparkline_ratio};

  #[test]
  fn drag_target_moves_by_row_heights_and_clamps() {
    assert_eq!(drag_target_index(0, 3, 44.0), 1);
    assert_eq!(drag_target_index(0, 3, 66.0), 2);
    assert_eq!(drag_target_index(2, 3, -500.0), 0, "首端夹住");
    assert_eq!(drag_target_index(2, 3, 500.0), 2, "尾端夹住");
    assert_eq!(drag_target_index(0, 3, 21.0), 0, "半行以内不算换位");
  }

  #[test]
  fn keyboard_selection_walks_and_clamps() {
    assert_eq!(sftp_next_selection(None, 3, 1), Some(0));
    assert_eq!(sftp_next_selection(None, 3, -1), Some(2));
    assert_eq!(sftp_next_selection(Some(1), 3, 1), Some(2));
    assert_eq!(sftp_next_selection(Some(2), 3, 1), Some(2), "尾部夹住");
    assert_eq!(sftp_next_selection(Some(0), 3, -1), Some(0), "首端夹住");
    assert_eq!(sftp_next_selection(Some(0), 0, 1), None, "空列表没有选中");
  }

  #[test]
  fn sparkline_ratio_resolves_idle_range_fluctuations() {
    let low = sparkline_ratio(2.0);
    let high = sparkline_ratio(7.0);
    assert!(high > low, "低占用区间的波动要能看出来");
    assert!((sparkline_ratio(0.0) - 0.06).abs() < 1e-6, "空占用给最低可见高度");
    assert!((sparkline_ratio(100.0) - 1.0).abs() < 1e-6);
  }
}
