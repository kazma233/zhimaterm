//! 窗口外壳：顶栏、侧栏、终端区、搜索条、主题浮层与模态层。
//!
//! 视图只装配，不持有业务状态；分屏拓扑来自 `Tab` 的 `PaneTree`，侧栏与
//! 运行面板拖动归 `resize_handle`，分屏尺寸归 `h_resizable` / `v_resizable`。

use std::rc::Rc;

use crate::icons;
use crate::panes::{MAX_SPLIT_RATIO, MIN_SPLIT_RATIO};
use crate::state::AppState;
use crate::terminal::terminal_pane;
use crate::title_bar::app_title_bar;
use crate::workspace::{LayoutSpec, SplitAxis};
use nsh_base::{HandleEdge, h_resizable, resizable_panel, resize_handle, v_resizable};
use nsh_core::{
  desktop::{TitleBarOptions, TitleBarStyle, WindowAttributes},
  element::desktop::current_window,
  prelude::*,
};
use zhimaterm_ui::scale::{text_body, text_caption};
use zhimaterm_ui::widgets::{chip_toggle, color, floating_card, icon_svg, text_input};

const SIDEBAR_MIN_WIDTH: f32 = 240.0;
const SIDEBAR_MAX_WIDTH: f32 = 560.0;
#[cfg(test)]
use crate::state::{DEFAULT_RUN_PANEL_WIDTH, DEFAULT_SIDEBAR_WIDTH};
const RUN_PANEL_MIN_WIDTH: f32 = 240.0;
const RUN_PANEL_MAX_WIDTH: f32 = 960.0;
const MIN_TERMINAL_WIDTH: f32 = 240.0;
const SEARCH_OVERLAY_MAX_WIDTH: f32 = 380.0;
const SEARCH_OVERLAY_INSET: f32 = 8.0;
/// nsh 面板组在两面格之间留的 1pt 分隔线，不计入任一格宽度。
const SPLIT_HANDLE_EXTENT: f32 = 1.0;

/// 运行面板在给定视口与侧栏宽度下的最大有效宽度：先给终端留足空间，再与拖拽上限取小。
pub fn max_run_panel_width(viewport_width: f32, sidebar_width: f32) -> f32 {
  (viewport_width - sidebar_width - MIN_TERMINAL_WIDTH).clamp(0., RUN_PANEL_MAX_WIDTH)
}

/// 运行面板拖拽换算：句柄在左缘，指针左移变宽。用上一拍位置作增量基线，
/// 越界夹住后反向 1px 就立即回到边界内，不要求先抵消越界距离。
pub fn resize_run_panel_width(current_width: f32, previous_x: f32, x: f32, max_width: f32) -> f32 {
  let upper = max_width.clamp(0., RUN_PANEL_MAX_WIDTH);
  let lower = RUN_PANEL_MIN_WIDTH.min(upper);
  (current_width - (x - previous_x)).clamp(lower, upper)
}

/// 运行面板的有效渲染宽度：期望宽度不得超过「视口 − 侧栏 − 终端最小宽度」。
pub fn effective_run_panel_width(desired: f32, viewport_width: f32, sidebar_width: f32) -> f32 {
  let available = (viewport_width - sidebar_width - MIN_TERMINAL_WIDTH).max(0.);
  desired.min(available)
}

/// 侧栏在当前视口下的最大宽度：面板展开时同时为终端与面板留出最小空间。
pub fn max_sidebar_width(viewport_width: f32, run_panel_open: bool) -> f32 {
  let reserved = MIN_TERMINAL_WIDTH + if run_panel_open { RUN_PANEL_MIN_WIDTH } else { 0. };
  (viewport_width - reserved).clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH)
}

/// 侧栏的有效渲染宽度：用户宽度随视口收紧，但始终落在侧栏的允许范围内。
pub fn effective_sidebar_width(desired: f32, viewport_width: f32, run_panel_open: bool) -> f32 {
  desired.clamp(SIDEBAR_MIN_WIDTH, max_sidebar_width(viewport_width, run_panel_open))
}

/// 侧栏拖拽换算：句柄在右缘，指针右移变宽；增量以上一拍位置为基线，夹取后
/// 反向 1px 立即跟手。上限随视口与面板开合收紧。
pub fn resize_sidebar_width(
  current_width: f32,
  previous_x: f32,
  x: f32,
  viewport_width: f32,
  run_panel_open: bool,
) -> f32 {
  (current_width + x - previous_x).clamp(SIDEBAR_MIN_WIDTH, max_sidebar_width(viewport_width, run_panel_open))
}

/// 搜索浮层在终端 pane 内的宽度：左右各留 8px，最宽 380px。
#[cfg(test)]
pub fn search_overlay_width(pane_width: f32) -> f32 {
  (pane_width - SEARCH_OVERLAY_INSET * 2.0).clamp(0., SEARCH_OVERLAY_MAX_WIDTH)
}

/// 终端 pane 在给定窗口与两侧栏宽度下的可用宽度；只用于搜索浮层边界测试。
#[cfg(test)]
pub fn terminal_pane_width(viewport_width: f32, sidebar_width: f32, run_panel_open: bool) -> f32 {
  let sidebar = effective_sidebar_width(sidebar_width, viewport_width, run_panel_open);
  let run_panel = if run_panel_open {
    effective_run_panel_width(DEFAULT_RUN_PANEL_WIDTH, viewport_width, sidebar)
  } else {
    0.0
  };
  (viewport_width - sidebar - run_panel).max(0.0)
}

fn title_window_attributes(title: String) -> WindowAttributes {
  let mut attributes = WindowAttributes::default();
  attributes.title = Some(title);
  let mut bar = TitleBarOptions::default();
  bar.style = TitleBarStyle::Hidden;
  bar.height = Some(px(crate::title_bar::TITLE_BAR_HEIGHT));
  attributes.title_bar = Some(bar);
  attributes
}

#[component]
pub fn Shell() -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let viewport_width = signal(0.0_f32);
  let viewport_for_layout = viewport_width;
  let title_state = state.clone();
  effect(move || {
    let _ = title_state.layout_rev.get();
    let _ = title_state.active.get();
    let _ = title_state.focus_rev.get();
    current_window().set(title_window_attributes(title_state.window_title()));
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
  // 本地/WSL shell 正常退出即收起对应格。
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
      view()
        .flex_1()
        .min_h(px(0.0))
        .flex_row()
        // 左右栏与终端共享同一行的实际宽度；窗口请求值在跨平台实现间可能不同步。
        .on_layout(move |frame: &Bounds<Points>| {
          let width = frame.size.width.0;
          if width > 0.0 && (viewport_for_layout.get_untracked() - width).abs() > 0.5 {
            viewport_for_layout.set(width);
          }
        })
        .child(sidebar_panel(state.clone(), viewport_width))
        .child(main_area(&state))
        .child({
          let open_state = state.clone();
          let panel_state = state.clone();
          when(
            move || open_state.run_panel_open.get(),
            move || run_panel_content(panel_state.clone(), viewport_width),
          )
        }),
    )
    .child(crate::modals::modal_layer())
    // toast 的消息信号必须在自己的 region 里读：Shell 组件体只跑一次，
    // 直接调用会让 set 之后的消息永远画不出来。
    .child(dynamic(move || toast(&state)))
}

fn sidebar_panel(state: Rc<AppState>, viewport_width: Signal<f32>) -> impl IntoElement {
  let drag_last_x = signal(0.0_f32);
  let width_state = state.clone();
  let width_viewport = viewport_width;
  let start_state = state.clone();
  let move_state = state.clone();
  view()
    .relative()
    .flex_none()
    .h_full()
    .w(move || {
      px(effective_sidebar_width(
        width_state.sidebar_width.get(),
        width_viewport.get(),
        width_state.run_panel_open.get(),
      ))
    })
    .child(crate::sidebar::sidebar())
    .child(
      resize_handle()
        .edge(HandleEdge::Trailing)
        .accessibility_label("调整侧栏宽度")
        .on_drag_start(move || {
          // 从当前显示宽度与零偏移起算，增量只跟随本次指针位移。
          start_state.sidebar_width.set(effective_sidebar_width(
            start_state.sidebar_width.get_untracked(),
            viewport_width.get_untracked(),
            start_state.run_panel_open.get_untracked(),
          ));
          drag_last_x.set(0.0);
        })
        .on_drag_move(move |offset: &Points| {
          let current = effective_sidebar_width(
            move_state.sidebar_width.get_untracked(),
            viewport_width.get_untracked(),
            move_state.run_panel_open.get_untracked(),
          );
          let next = resize_sidebar_width(
            current,
            drag_last_x.get_untracked(),
            offset.0,
            viewport_width.get_untracked(),
            move_state.run_panel_open.get_untracked(),
          );
          move_state.sidebar_width.set(next);
          drag_last_x.set(offset.0);
        })
        .child(
          view()
            .w(px(1.0))
            .h_full()
            .bg(move || color(zhimaterm_ui::theme::tokens().border_subtle)),
        ),
    )
}

fn run_panel_content(state: Rc<AppState>, viewport_width: Signal<f32>) -> impl IntoElement {
  let drag_last_x = signal(0.0_f32);
  let width_state = state.clone();
  let width_viewport = viewport_width;
  let style_state = state.clone();
  let start_state = state.clone();
  let move_state = state.clone();
  let body_state = state;
  view()
    .test_id("run-panel")
    .relative()
    .flex_none()
    .h_full()
    .min_w(px(0.0))
    .overflow_hidden()
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
    .w(move || {
      let sidebar_width = effective_sidebar_width(
        width_state.sidebar_width.get(),
        width_viewport.get(),
        width_state.run_panel_open.get(),
      );
      px(effective_run_panel_width(
        width_state.run_panel_width.get(),
        width_viewport.get(),
        sidebar_width,
      ))
    })
    .style_when(
      move || {
        let sidebar_width = effective_sidebar_width(
          style_state.sidebar_width.get(),
          viewport_width.get(),
          style_state.run_panel_open.get(),
        );
        effective_run_panel_width(style_state.run_panel_width.get(), viewport_width.get(), sidebar_width) <= 0.0
      },
      |style| style.hidden(),
    )
    .child(dynamic(move || {
      let _ = body_state.active.get();
      let _ = body_state.layout_rev.get();
      let _ = body_state.focus_rev.get();
      crate::sidebar::run_panel(&body_state)
    }))
    .child(
      resize_handle()
        .edge(HandleEdge::Leading)
        .accessibility_label("调整运行面板宽度")
        .on_drag_start(move || {
          // 从当前显示宽度与零偏移起算，增量只跟随本次指针位移。
          let sidebar_width = effective_sidebar_width(
            start_state.sidebar_width.get_untracked(),
            viewport_width.get_untracked(),
            start_state.run_panel_open.get_untracked(),
          );
          start_state.run_panel_width.set(effective_run_panel_width(
            start_state.run_panel_width.get_untracked(),
            viewport_width.get_untracked(),
            sidebar_width,
          ));
          drag_last_x.set(0.0);
        })
        .on_drag_move(move |offset: &Points| {
          let sidebar_width = effective_sidebar_width(
            move_state.sidebar_width.get_untracked(),
            viewport_width.get_untracked(),
            move_state.run_panel_open.get_untracked(),
          );
          let max_width = max_run_panel_width(viewport_width.get_untracked(), sidebar_width);
          let current = effective_run_panel_width(
            move_state.run_panel_width.get_untracked(),
            viewport_width.get_untracked(),
            sidebar_width,
          );
          let next = resize_run_panel_width(current, drag_last_x.get_untracked(), offset.0, max_width);
          move_state.run_panel_width.set(next);
          drag_last_x.set(offset.0);
        })
        .child(
          view()
            .w(px(1.0))
            .h_full()
            .bg(move || color(zhimaterm_ui::theme::tokens().border_subtle)),
        ),
    )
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
              .text_size(text_body())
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
        .child(render_layout(&spec, &tab, &state, &[]))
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
  state.search_input_ref.replace(Some(input));
  {
    let focus_state = state.clone();
    input.on_focus_in(move || {
      focus_state.run_panel_focused.set(false);
      focus_state.sidebar_filter_focused.set(false);
      focus_state.terminal_search_focused.set(true);
    });
  }
  {
    let blur_state = state.clone();
    input.on_focus_out(move || blur_state.terminal_search_focused.set(false));
  }
  view()
    .absolute()
    .flex_row()
    .justify_end()
    .top(px(SEARCH_OVERLAY_INSET))
    .left(px(SEARCH_OVERLAY_INSET))
    .right(px(SEARCH_OVERLAY_INSET))
    .child(
      floating_card()
        .test_id("terminal-search-overlay")
        .w_full()
        .max_w(px(SEARCH_OVERLAY_MAX_WIDTH))
        .px_2()
        .py_2()
        .gap_2()
        .flex_row()
        .items_center()
        .child(
          text_input("搜索终端输出")
            .test_id("terminal-search-input")
            .element_ref(&input)
            .flex_1()
            .min_w(px(0.0))
            .value(move || Some(query.get().into()))
            .border_color(move || {
              if outcome.get().is_some_and(|result| result.is_invalid()) {
                color(zhimaterm_ui::theme::tokens().danger)
              } else {
                color(zhimaterm_ui::theme::tokens().border_control)
              }
            })
            .on_change(move |text: &String| {
              query.set(text.to_owned());
              search_state.run_search(zhimaterm_terminal::SearchDirection::Forward);
            })
            .on_submit(move |_: &String| {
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
          .text_size(text_caption())
          .text_color(move || {
            if outcome.get().is_some_and(|result| result.is_invalid()) {
              color(zhimaterm_ui::theme::tokens().danger_text)
            } else {
              color(zhimaterm_ui::theme::tokens().fg_muted)
            }
          }),
        )
        .child(chip_toggle(
          "正则",
          move || regex.get(),
          move || {
            // 正则切换是开关：选中态由 chip_toggle 统一走 accent 与 selected 无障碍状态。
            regex_state.search_regex.update(|value| *value = !*value);
            regex_state.run_search(zhimaterm_terminal::SearchDirection::Forward);
          },
        ))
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
        })),
    )
    .into_element()
}

/// 路径用逐层分支号而非 PaneId：同一次布局内稳定，拖动回调能准确定位自己的 split。
fn child_path(path: &[u8], branch: u8) -> Vec<u8> {
  let mut child = path.to_vec();
  child.push(branch);
  child
}

fn split_available_extent(extent: f32) -> Option<f32> {
  let available = extent - SPLIT_HANDLE_EXTENT;
  (available.is_finite() && available > 0.0).then_some(available)
}

/// 首格尺寸是面板组沿轴长度的可用部分乘以比例；比例边界与持久化口径一致。
fn split_first_extent(extent: f32, ratio: f32) -> Option<f32> {
  split_available_extent(extent).map(|available| available * ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO))
}

fn split_min_extent(extent: f32) -> Option<f32> {
  split_available_extent(extent).map(|available| available * MIN_SPLIT_RATIO)
}

fn split_max_extent(extent: f32) -> Option<f32> {
  split_available_extent(extent).map(|available| available * MAX_SPLIT_RATIO)
}

fn split_ratio_from_sizes(sizes: &[Points]) -> Option<f32> {
  let [first, second] = sizes else {
    return None;
  };
  let total = first.0 + second.0;
  (first.0.is_finite() && second.0.is_finite() && total.is_finite() && total > 0.0).then_some(first.0 / total)
}

fn render_layout(spec: &LayoutSpec, tab: &Rc<crate::state::Tab>, state: &Rc<AppState>, path: &[u8]) -> AnyElement {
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
      ratio,
      first,
      second,
    } => {
      let first_path = child_path(path, 0);
      let second_path = child_path(path, 1);
      let first_el = render_layout(first, tab, state, &first_path);
      let second_el = render_layout(second, tab, state, &second_path);
      let extent = signal(0.0_f32);
      let ratio_revision = signal(0_u64);
      let extent_for_layout = extent;
      let layout_axis = *axis;
      let fallback_ratio = *ratio;

      let resize_tab = tab.clone();
      let resize_state = state.clone();
      let ratio_path = path.to_vec();
      let resize_revision = ratio_revision;
      let first_tab = tab.clone();
      let first_size_path = path.to_vec();
      let first_size_revision = ratio_revision;
      let first_size_extent = extent;
      let first_min_extent = extent;
      let first_max_extent = extent;
      let second_min_extent = extent;

      let group = if *axis == SplitAxis::SideBySide {
        h_resizable().handle_class("w-px bg-border")
      } else {
        v_resizable().handle_class("h-px bg-border")
      };
      group
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .handle_accessibility_label("调整分屏比例")
        .on_layout(move |frame: &nsh_core::geometry::Bounds<Points>| {
          // 面板组先量到可用长度，首格才能把比例换算成受控 size。
          let current = match layout_axis {
            SplitAxis::SideBySide => frame.size.width.0,
            SplitAxis::Stacked => frame.size.height.0,
          };
          extent_for_layout.set(current);
        })
        .on_resize(move |sizes: &Vec<Points>| {
          let Some(ratio) = split_ratio_from_sizes(sizes) else {
            return;
          };
          let updated = resize_tab.tree.borrow_mut().update_split_ratio(&ratio_path, ratio);
          if updated {
            resize_state.request_save_workspace();
            // 只刷新本面板的受控 size；不 bump layout_rev，终端组件与 worker 不重建。
            resize_revision.update(|revision| *revision += 1);
          }
        })
        .child(
          resizable_panel()
            .size(move || {
              let _ = first_size_revision.get();
              let ratio = first_tab
                .tree
                .borrow()
                .split_ratio(&first_size_path)
                .unwrap_or(fallback_ratio);
              split_first_extent(first_size_extent.get(), ratio).map(px)
            })
            .min_size(move || px(split_min_extent(first_min_extent.get()).unwrap_or(0.0)))
            .max_size(move || split_max_extent(first_max_extent.get()).map(px))
            .child(first_el),
        )
        .child(
          resizable_panel()
            .min_size(move || px(split_min_extent(second_min_extent.get()).unwrap_or(0.0)))
            .child(second_el),
        )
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
          .text_size(text_body())
          .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
      ),
    )
    .into_element()
}

#[cfg(test)]
mod tests {
  use super::{
    DEFAULT_RUN_PANEL_WIDTH, DEFAULT_SIDEBAR_WIDTH, RUN_PANEL_MAX_WIDTH, RUN_PANEL_MIN_WIDTH,
    effective_run_panel_width, effective_sidebar_width, max_run_panel_width, max_sidebar_width, resize_run_panel_width,
    resize_sidebar_width, search_overlay_width, split_first_extent, split_ratio_from_sizes, terminal_pane_width,
    title_window_attributes,
  };
  use nsh_core::geometry::Points;

  #[test]
  fn restored_ratio_drives_the_first_panel_extent() {
    let first = split_first_extent(701.0, 0.7).unwrap();
    assert!((first - 490.0).abs() < 0.01, "700 可用长度乘 0.7: {first}");
    let clamped = split_first_extent(701.0, 0.99).unwrap();
    assert!((clamped - 595.0).abs() < 0.01, "上限夹到 0.85: {clamped}");
    assert_eq!(split_first_extent(1.0, 0.7), None, "只剩分隔线时无可分空间");
  }

  #[test]
  fn reported_panel_sizes_map_to_the_persisted_ratio() {
    let ratio = split_ratio_from_sizes(&[Points(350.0), Points(150.0)]).unwrap();
    assert!((ratio - 0.7).abs() < 1e-6, "首格占比: {ratio}");
    assert_eq!(split_ratio_from_sizes(&[Points(0.0), Points(0.0)]), None);
    assert_eq!(split_ratio_from_sizes(&[Points(1.0)]), None);
  }

  #[test]
  fn run_panel_drag_widens_left_and_clamps_to_bounds() {
    let max = RUN_PANEL_MAX_WIDTH;
    assert_eq!(resize_run_panel_width(400., 0., -100., max), 500., "向左 100 变宽 100");
    assert_eq!(resize_run_panel_width(400., 0., 100., max), 300., "向右 100 变窄 100");
    assert_eq!(
      resize_run_panel_width(400., 0., -10_000., max),
      RUN_PANEL_MAX_WIDTH,
      "拖出上限夹在最大值"
    );
    assert_eq!(
      resize_run_panel_width(400., 0., 10_000., max),
      RUN_PANEL_MIN_WIDTH,
      "拖出下限夹在最小值"
    );
  }

  #[test]
  fn run_panel_drag_clamps_to_the_viewport_max() {
    assert_eq!(max_run_panel_width(1600., 340.), 960., "宽窗口夹在拖拽上限");
    assert_eq!(max_run_panel_width(900., 340.), 320., "900 - 340 - 240 = 320");
    assert_eq!(max_run_panel_width(640., 340.), 60., "最小窗口让位");
    assert_eq!(max_run_panel_width(500., 340.), 0., "不够保留终端时夹到 0");
    assert_eq!(resize_run_panel_width(320., 0., -100., 320.), 320., "上限不越界");
    assert_eq!(resize_run_panel_width(240., 0., 100., 320.), 240., "下限不越界");
    assert_eq!(resize_run_panel_width(0., 0., 100., 0.), 0.);
  }

  #[test]
  fn run_panel_drag_reverses_one_pixel_after_clamping() {
    let upper = 320.;
    let mut width = resize_run_panel_width(300., 0., -500., upper);
    assert_eq!(width, upper, "越界先夹在上限");
    width = resize_run_panel_width(width, -500., -499., upper);
    assert_eq!(width, upper - 1., "反向 1px 立即从上限退开");

    let mut width = resize_run_panel_width(RUN_PANEL_MIN_WIDTH, 0., 500., upper);
    assert_eq!(width, RUN_PANEL_MIN_WIDTH, "越界先夹在下限");
    width = resize_run_panel_width(width, 500., 499., upper);
    assert_eq!(width, RUN_PANEL_MIN_WIDTH + 1., "反向 1px 立即从下限退开");
  }

  #[test]
  fn run_panel_effective_width_yields_to_the_terminal() {
    assert_eq!(effective_run_panel_width(400., 1600., 340.), 400., "宽窗口保持期望宽度");
    assert_eq!(
      effective_run_panel_width(400., 900., 340.),
      320.,
      "900 - 340 - 240 = 320"
    );
    assert_eq!(effective_run_panel_width(400., 640., 340.), 60., "最小窗口下让位");
    assert_eq!(
      effective_run_panel_width(400., 500., 340.),
      0.,
      "不足以保留终端最小宽度时夹到 0"
    );
    assert_eq!(
      effective_run_panel_width(300., 1200., 340.),
      300.,
      "期望宽度小于可用空间时不变"
    );
  }

  #[test]
  fn sidebar_max_width_reserves_terminal_and_panel() {
    assert_eq!(max_sidebar_width(1600., true), 560., "宽窗口夹在侧栏上限");
    assert_eq!(max_sidebar_width(640., true), 240., "640 - 240 - 240 = 160，夹到 240");
    assert_eq!(max_sidebar_width(900., true), 420., "900 - 240 - 240 = 420");
    assert_eq!(max_sidebar_width(640., false), 400., "面板收起：640 - 240 = 400");
    assert_eq!(max_sidebar_width(500., false), 260., "500 - 240 = 260");
    assert_eq!(max_sidebar_width(300., true), 240., "极窄窗口不低于侧栏最小宽");
  }

  #[test]
  fn sidebar_drag_clamps_to_the_viewport_aware_max() {
    assert_eq!(
      resize_sidebar_width(340., 0., 100., 900., true),
      420.,
      "900 宽展开面板上限 420"
    );
    assert_eq!(
      resize_sidebar_width(340., 0., -100., 900., true),
      240.,
      "左移夹在最小宽"
    );
    assert_eq!(
      resize_sidebar_width(340., 0., 900., 900., true),
      420.,
      "右移夹在当前上限"
    );
    assert_eq!(
      resize_sidebar_width(340., 0., 900., 900., false),
      560.,
      "面板收起后上限放宽到 560"
    );
  }

  #[test]
  fn sidebar_drag_reverses_one_pixel_after_clamping() {
    let mut width = resize_sidebar_width(550., 0., 500., 900., false);
    assert_eq!(width, 560., "越界先夹在上限");
    width = resize_sidebar_width(width, 500., 499., 900., false);
    assert_eq!(width, 559., "反向 1px 立即从上限退开");

    let mut width = resize_sidebar_width(260., 0., -500., 900., false);
    assert_eq!(width, 240., "越界先夹在下限");
    width = resize_sidebar_width(width, -500., -499., 900., false);
    assert_eq!(width, 241., "反向 1px 立即从下限退开");
  }

  #[test]
  fn search_overlay_stays_inside_default_and_minimum_terminal_panes() {
    let pane_default = terminal_pane_width(1280., DEFAULT_SIDEBAR_WIDTH, true);
    assert_eq!(pane_default, 680., "1280 默认窗口留给终端的净宽");
    assert_eq!(search_overlay_width(pane_default), 380., "宽 pane 保持 380 上限");

    let pane_640 = terminal_pane_width(640., DEFAULT_SIDEBAR_WIDTH, true);
    assert_eq!(pane_640, 240., "640 窗口的最窄终端 pane");
    assert_eq!(search_overlay_width(pane_640), 224., "窄 pane 内搜索条不再固定 380");

    let pane_without_panel = terminal_pane_width(1280., DEFAULT_SIDEBAR_WIDTH, false);
    assert_eq!(search_overlay_width(pane_without_panel), 380., "宽 pane 保持 380 上限");
  }

  #[test]
  fn title_attributes_do_not_override_window_size_limits() {
    let attributes = title_window_attributes("会话 — ZhimaTerm".to_owned());
    assert_eq!(attributes.title.as_deref(), Some("会话 — ZhimaTerm"));
    assert!(attributes.min_size.is_none(), "首帧标题属性不得覆盖 nsh.json minSize");
    assert!(attributes.max_size.is_none());
    assert!(attributes.title_bar.is_some());
  }

  #[test]
  fn narrow_window_clamps_sidebar_and_run_panel() {
    assert_eq!(DEFAULT_SIDEBAR_WIDTH, 280.0);
    assert_eq!(DEFAULT_RUN_PANEL_WIDTH, 320.0);
    assert_eq!(
      terminal_pane_width(1280., DEFAULT_SIDEBAR_WIDTH, true),
      680.,
      "默认窗口把约 680pt 留给终端"
    );
    assert_eq!(
      effective_sidebar_width(340., 640., true),
      240.,
      "面板展开时给终端和面板留位"
    );
    assert_eq!(
      effective_sidebar_width(560., 900., false),
      560.,
      "面板收起时侧栏可用满上限"
    );
    assert_eq!(
      effective_run_panel_width(400., 640., 240.),
      160.,
      "窄窗口优先保住终端最小宽"
    );
    assert_eq!(
      effective_run_panel_width(400., 400., 240.),
      0.,
      "无法同时容纳时面板让位"
    );
  }
}
