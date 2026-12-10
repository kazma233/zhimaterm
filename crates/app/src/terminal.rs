//! 终端格视图：nsh Terminal 负责绘制、选择、输入法与按键编码，画面数据来自
//! 会话 worker 的只读快照。
//!
//! 这是 ADR-072 的关键适配：worker 仍是终端状态（网格、回滚、选区、搜索、
//! 查询应答）的唯一所有者；UI 侧实现 [`TerminalEmulator`]，把快照逐行交给
//! nsh 的虚拟列表。nsh 把用户输入编码成字节后经 `Session::write` 原样送回
//! worker，worker 再写入 PTY。这样视图层不重复解析 VT，也不持有终端模式。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use nsh_base::{
  Terminal, TerminalApi, TerminalColor, TerminalCursor, TerminalEmulator, TerminalEmulatorFactory, TerminalLine,
  TerminalModes, TerminalRun, TerminalSize, TerminalStyle, terminal,
};
use nsh_core::element::ImageSrc;
use nsh_core::element::desktop::current_window;
use nsh_core::keymap::{OverFocused, When};
use nsh_core::prelude::*;
use zhimaterm_base::input::{CellSide, GestureModifiers, MouseAction, MouseButton, MouseGesture, WheelDirection};
use zhimaterm_terminal::{
  CursorKind, ImageLayer, ImagePlacement, ImageSourceRect, TerminalLink, TerminalSnapshot, UnderlineKind,
};

/// kitty 图像纹理缓存：同一 (image_id, generation, source) 只构造一次 ImageSrc。
type ImageCache = Rc<RefCell<HashMap<(u32, u64, ImageSourceRect), ImageSrc>>>;

use crate::icons;
use crate::state::AppState;
use crate::workspace::PaneId;
use zhimaterm_ui::scale::{text_body, text_caption, text_meta};
use zhimaterm_ui::widgets::{color, floating_card, icon_svg, primary_button, secondary_button};

/// 快照驱动的 emulator：`line()` 按需把 worker 的一行转成 nsh 的样式行。
struct SnapshotEmulator {
  snapshot: Rc<RefCell<Option<TerminalSnapshot>>>,
  /// 悬停的链接：`line()` 据此给同一目标的所有 run 加下划线。
  hovered: Rc<RefCell<Option<TerminalLink>>>,
}

impl SnapshotEmulator {
  fn with_hover(snapshot: Rc<RefCell<Option<TerminalSnapshot>>>, hovered: Rc<RefCell<Option<TerminalLink>>>) -> Self {
    Self { snapshot, hovered }
  }
}

impl TerminalEmulator for SnapshotEmulator {
  fn feed(&mut self, _bytes: &[u8]) {
    // 输出由 worker 解析；UI 只通过 `TerminalApi::write` 的空串触发重绘。
  }

  fn resize(&mut self, _size: TerminalSize) {}

  fn line_count(&self) -> usize {
    self
      .snapshot
      .borrow()
      .as_ref()
      .map(|snapshot| snapshot.rows.len())
      .unwrap_or(0)
  }

  fn line(&self, index: usize) -> TerminalLine {
    let snapshot = self.snapshot.borrow();
    let Some(snapshot) = snapshot.as_ref() else {
      return TerminalLine::default();
    };
    let Some(runs) = snapshot.rows.get(index) else {
      return TerminalLine::default();
    };
    let highlight = snapshot
      .search_highlight
      .as_ref()
      .filter(|highlight| highlight.row == index)
      .map(|highlight| highlight.columns.clone());
    let mut column = 0usize;
    let mut converted = Vec::with_capacity(runs.len());
    for run in runs {
      let end = column + run.columns;
      let mut style = TerminalStyle::default();
      // 快照已解析 OSC 10/11，默认前景/背景也要写回，不能被 nsh 主题覆盖。
      style.fg = Some(terminal_color(run.foreground));
      style.bg = Some(terminal_color(run.background));
      style.bold = run.bold;
      style.italic = run.italic;
      style.underline = run.underline != UnderlineKind::None
        || self
          .hovered
          .borrow()
          .as_ref()
          .is_some_and(|hovered| run.link.as_ref() == Some(hovered));
      style.strikethrough = run.strikethrough;
      // 块元素/制表线由格子的几何 canvas 补画；隐藏字形避免行高与字形框
      // 之间出现白缝。带下划线/删除线的块 run 仍走字形路径（ADR-034）。
      style.hidden = run.hidden || block_run_uses_geometry(run);
      if run.selected {
        // worker 的选区用前景/背景反相表示，与块状光标一致。
        style.fg = Some(terminal_color(run.background));
        style.bg = Some(terminal_color(run.foreground));
      }
      if highlight
        .as_ref()
        .is_some_and(|range| column < range.end && end > range.start)
      {
        let overlay = zhimaterm_ui::theme::tokens().search_highlight;
        style.bg = Some(terminal_color(composite(run.background, overlay)));
      }
      converted.push(TerminalRun::new(run.text.clone(), style));
      column = end;
    }
    TerminalLine::new(converted)
  }

  fn cursor(&self) -> Option<TerminalCursor> {
    let snapshot = self.snapshot.borrow();
    let snapshot = snapshot.as_ref()?;
    let cursor = snapshot.cursor_cell?;
    let visible = snapshot
      .rows
      .get(cursor.row)
      .is_some_and(|runs| runs.iter().any(|run| run.cursor));
    if !visible {
      return None;
    }
    let mut position = TerminalCursor::default();
    position.col = cursor.column as u16;
    position.row = cursor.row as u16;
    Some(position)
  }

  fn cursor_position(&self) -> TerminalCursor {
    let snapshot = self.snapshot.borrow();
    let Some(snapshot) = snapshot.as_ref() else {
      return TerminalCursor::default();
    };
    let mut position = TerminalCursor::default();
    if let Some(cursor) = snapshot.cursor_cell {
      position.col = cursor.column as u16;
      position.row = cursor.row as u16;
    }
    position
  }

  fn take_events(&mut self) -> Vec<nsh_base::TerminalEmulatorEvent> {
    Vec::new()
  }

  fn modes(&self) -> TerminalModes {
    let snapshot = self.snapshot.borrow();
    let Some(snapshot) = snapshot.as_ref() else {
      return TerminalModes::default();
    };
    let mut modes = TerminalModes::default();
    modes.application_cursor = snapshot.application_cursor;
    modes.bracketed_paste = snapshot.bracketed_paste;
    modes
  }
}

/// 块元素/制表线是否交给几何 canvas：带装饰的块 run 仍画字形。
fn block_run_uses_geometry(run: &zhimaterm_terminal::TerminalRun) -> bool {
  run.block && run.underline == UnderlineKind::None && !run.strikethrough && !run.hidden
}

/// 把带 alpha 的叠加色混到底色上（0xRRGGBBAA）。
fn composite(background: u32, overlay: u32) -> u32 {
  let alpha = (overlay & 0xff) as f32 / 255.0;
  let blend = |shift: u32| -> u32 {
    let bottom = ((background >> shift) & 0xff) as f32;
    let top = ((overlay >> shift) & 0xff) as f32;
    (bottom * (1.0 - alpha) + top * alpha).round() as u32
  };
  (blend(16) << 16) | (blend(8) << 8) | blend(0)
}

fn terminal_color(color: u32) -> TerminalColor {
  TerminalColor::Rgb(
    ((color >> 16) & 0xff) as u8,
    ((color >> 8) & 0xff) as u8,
    (color & 0xff) as u8,
  )
}

/// 一个格的终端组件。
#[derive(Clone, PartialEq, Props)]
pub struct TerminalPaneProps {
  pub entry_id: usize,
  pub tab: usize,
  pub pane: PaneId,
}

/// 绘制一个会话格。
#[component]
pub fn TerminalPane(props: TerminalPaneProps) -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let entry = state
    .entry_by_id(props.entry_id)
    .expect("the terminal pane names a live session");
  let snapshot = entry.snapshot.clone();
  let hovered_link = Rc::new(RefCell::new(None::<TerminalLink>));
  let emulator_hover = hovered_link.clone();
  provide_context(TerminalEmulatorFactory::new(move |_size, _scrollback| {
    Box::new(SnapshotEmulator::with_hover(snapshot.clone(), emulator_hover.clone()))
  }));

  let term = component_ref::<Terminal>();
  // 按键接管表的子组件要用同一个组件句柄；句柄可复制，终端元素照常挂 ref。
  provide_context(term);
  // 句柄进注册表：键盘路径（会话列表 Enter/Esc）把焦点交回聚焦格终端用；
  // 组件卸载（分屏关格、换标签）时随 owner 撤号（ADR-074 §2）。
  state.register_terminal(props.tab, props.pane, term);
  {
    let state = state.clone();
    let tab = props.tab;
    let pane = props.pane;
    cleanup(move || state.unregister_terminal(tab, pane));
  }
  // 块元素几何 canvas 的绘制区高度：由布局回调给出，行从底部对齐。
  let grid_height = signal(0.0f32);
  let geometry_snapshot = entry.snapshot.clone();
  let marker_snapshot = entry.snapshot.clone();
  let geometry_revision = entry.revision;
  let image_snapshot = entry.snapshot.clone();
  let image_revision = entry.revision;
  let image_cache: ImageCache = Rc::new(RefCell::new(HashMap::new()));
  let view_entry = entry.clone();
  effect(move || {
    // worker 的帧没有主动重绘入口：空写入只更新 nsh 的版本信号，让虚拟
    // 列表重新读取本 emulator 的快照。
    view_entry.revision.get();
    if let Some(api) = term.api::<TerminalApi>() {
      api.write(String::new());
    }
  });

  // 字体/行高变化后，nsh Terminal 的布局要等下一帧才用上新值；等到下一帧
  // 再空写一次，推动虚拟列表按新字号重排。
  let font_term = term;
  let font_state = state.clone();
  effect(move || {
    let _ = font_state.font_size.get();
    let _ = font_state.font_family.get();
    let _ = font_state.line_height.get();
    let term = font_term;
    spawn(async move {
      next_frame().await;
      if let Some(api) = term.api::<TerminalApi>() {
        api.write(String::new());
      }
    });
  });

  // kitty 键盘模式随快照同步：按键接管表据此决定 Esc/修饰文本键走 CSI u。
  let kitty = signal(false);
  let kitty_entry = entry.clone();
  effect(move || {
    let _ = kitty_entry.revision.get();
    let next = kitty_entry
      .snapshot
      .borrow()
      .as_ref()
      .is_some_and(|snapshot| snapshot.kitty_disambiguate);
    if kitty.get_untracked() != next {
      kitty.set(next);
    }
  });

  // 终端真实键盘焦点：nsh 的隐藏输入在组件内部，外层元素用 focus-within
  // 观察；只有这里为真时才挂按键接管表，侧栏/搜索框/模态的键不会被抢走。
  let terminal_focused = signal(false);
  let term_focus_ref = element_ref();
  let focus_in_state = state.clone();
  let focus_in_tab = props.tab;
  let focus_in_pane = props.pane;
  term_focus_ref.on_focus_in(move || {
    terminal_focused.set(true);
    // nsh Terminal 的 on_press 只聚焦它自己的隐藏输入框，按压不会冒泡到
    // 外层；键盘焦点进入本格时把 AppState 的 focused_pane 一起同步，焦点
    // 描边、按键接管与 PTY 焦点上报才不会停在旧格。
    let already = focus_in_state
      .active_tab()
      .is_some_and(|tab| tab.id == focus_in_tab && tab.focused_pane() == focus_in_pane);
    if !already {
      focus_in_state.focus_pane(focus_in_tab, focus_in_pane);
    }
  });
  term_focus_ref.on_focus_out(move || terminal_focused.set(false));
  let keys_active = signal(false);
  let window = current_window();

  // 回看标记：滚动开始时锚定视口边缘的内容行，滚回实时视图即清空。
  let scroll_anchor = Rc::new(Cell::new(None::<i32>));
  let scroll_last_up = Rc::new(Cell::new(false));
  let marker_at = Rc::new(Cell::new(None::<std::time::Instant>));
  let marker_alpha = signal(0.0f32);

  // 光标形状/闪烁随快照同步：nsh 只暴露 cursor_class/style，形状用宽度/高度
  // 类模拟，闪烁用 500ms 开关；块光标的文字反相 nsh 0.8 做不到（已知差异）。
  let cursor_shape = signal(CursorKind::Block);
  let blink_on = signal(true);
  let blink_enabled = signal(false);
  let blink_started = stored(false);
  let cursor_entry = entry.clone();
  effect(move || {
    let _ = cursor_entry.revision.get();
    let snapshot = cursor_entry.snapshot.borrow();
    let Some(snapshot) = snapshot.as_ref() else {
      return;
    };
    if cursor_shape.get_untracked() != snapshot.cursor_shape {
      cursor_shape.set(snapshot.cursor_shape);
    }
    if blink_enabled.get_untracked() != snapshot.cursor_blinking {
      blink_enabled.set(snapshot.cursor_blinking);
      blink_on.set(true);
    }
    if snapshot.cursor_blinking && !blink_started.with(|started| *started) {
      blink_started.with(|started| *started = true);
      set_interval(Duration::from_millis(500), move || {
        if blink_enabled.get_untracked() {
          blink_on.update(|on| *on = !*on);
        }
      });
    }
  });

  let font_size = state.font_size;
  let font_family = state.font_family;
  let line_height = state.line_height;
  let data_entry = entry.clone();
  let resize_entry = entry.clone();
  let mouse_entry = entry.clone();
  let search_entry = entry.clone();
  let search_state = state.clone();
  let search_effect_state = state.clone();
  let focus_state = state.clone();
  let focus_entry = entry.clone();
  let notice_state = state.clone();
  let notice_entry = entry.clone();
  let focus_term = term;
  let search_input = element_ref();
  let mouse_family = font_family;
  let mouse_size = font_size;
  let wheel_entry = entry.clone();
  let wheel_family = font_family;
  let wheel_size = font_size;
  let wheel_snapshot = entry.snapshot.clone();
  let wheel_anchor = scroll_anchor.clone();
  let wheel_last_up = scroll_last_up.clone();
  let wheel_marker_at = marker_at.clone();
  let wheel_marker_alpha = marker_alpha;
  let wheel_remainder = Rc::new(Cell::new((0.0f32, 0.0f32)));
  let pressed = Rc::new(Cell::new(None::<MouseButton>));
  let tab = props.tab;
  let pane = props.pane;
  // 本格是否持有分屏焦点：闭包订阅 focus_rev 与 active，焦点切换只重算
  // 这些闭包，不再重建分屏树（layout_rev 只承载结构变化）。
  let focus_rev = state.focus_rev;
  let focused_active = state.active;
  let focused_state = state.clone();
  let focused = move || {
    focus_rev.get();
    if focused_active.get() != Some(tab) {
      return false;
    }
    focused_state
      .active_tab()
      .is_some_and(|active| active.focused_pane() == pane)
  };
  let focused_for_effect = focused.clone();
  let entry_id = props.entry_id;
  let key_state = state.clone();
  let press_state = state.clone();
  let apple = nsh_core::element::apple_keys();
  let multi_pane = state
    .tabs
    .get()
    .into_iter()
    .find(|candidate| candidate.id == tab)
    .is_some_and(|candidate| candidate.tree.borrow().panes().len() > 1);

  // 活动标签/分屏焦点/搜索与模态关闭后把键盘焦点交回终端；首帧 API
  // 可能尚未注册，等下一帧再试。
  effect(move || {
    let is_focused = focused_for_effect();
    let search_open = focus_state.search_open.get();
    let modal_open = !focus_state.modal.get().is_none();
    // 焦点上报是边沿事件：窗口激活、格焦点、搜索/模态都要参与；切格/切
    // 标签/失焦会发 false，前台程序才不会一直以为自己是焦点（ADR-003）。
    let window_active = window.state().is_none_or(|state| state.focused);
    let report = is_focused && terminal_focused.get() && window_active && !search_open && !modal_open;
    focus_entry.report_focus(report);
    if keys_active.get_untracked() != report {
      keys_active.set(report);
    }
    // 会话列表键盘导航期间不抢焦点（ADR-061）：↑↓ 切换会话后焦点留在列表，
    // 下一次方向键不能落进 shell；列表失焦（Enter/Esc/点击）后恢复自动对焦。
    if is_focused && !search_open && !modal_open && !focus_state.session_list_focused.get() {
      let term = focus_term;
      spawn(async move {
        for _ in 0..5 {
          next_frame().await;
          if let Some(api) = term.api::<TerminalApi>() {
            api.focus();
            break;
          }
        }
      });
    }
  });
  let cleanup_entry = entry.clone();
  cleanup(move || cleanup_entry.report_focus(false));

  // 搜索输入框打开即聚焦；关闭时上面的 effect 会把焦点还给终端。
  effect(move || {
    if search_effect_state.search_open.get() {
      let input = search_input;
      spawn(async move {
        next_frame().await;
        input.focus();
      });
    }
  });

  let down_entry = mouse_entry.clone();
  let down_family = mouse_family;
  let down_size = mouse_size;
  let down_pressed = pressed.clone();
  let down_snapshot = entry.snapshot.clone();
  let down_line_height = line_height;
  let down_grid_height = grid_height;
  let up_entry = mouse_entry.clone();
  let up_family = mouse_family;
  let up_size = mouse_size;
  let up_pressed = pressed.clone();
  let move_entry = mouse_entry.clone();
  let move_family = mouse_family;
  let move_size = mouse_size;
  let move_pressed = pressed.clone();
  let move_snapshot = entry.snapshot.clone();
  let move_line_height = line_height;
  let move_grid_height = grid_height;
  let move_hovered = hovered_link.clone();
  let move_term = term;
  let leave_hovered = hovered_link.clone();
  let leave_term = term;
  let right_entry = mouse_entry.clone();
  let right_family = mouse_family;
  let right_size = mouse_size;

  view()
    .test_id("terminal-pane")
    .flex_1()
    .min_w(px(0.0))
    .min_h(px(0.0))
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_terminal))
    .on_press({
      let focused = focused.clone();
      move || {
        if !focused() {
          press_state.focus_pane(tab, pane);
        }
      }
    })
    .on_press_down(move |event: &PressEvent| {
      // 点击本格即「看过」：清掉这一格的响铃标记（GPUI 基线两路清铃之一）。
      down_entry.clear_bell();
      // ⌘/Ctrl+点击链接：只打开目标，不把这一下发给 PTY（与 GPUI 基线同义）。
      let link_modifier = if cfg!(target_os = "macos") {
        event.modifiers.cmd
      } else {
        event.modifiers.ctrl
      };
      if link_modifier
        && let Some(link) = link_at(
          &down_snapshot,
          &down_family.get(),
          down_size.get(),
          down_line_height.get(),
          down_grid_height.get(),
          event.position.x.0,
          event.position.y.0,
        )
      {
        if let TerminalLink::Url(url) = link {
          spawn(async move {
            if !nsh_core::element::open_url(url.to_string()).await {
              log::warn!(target: "zhimaterm_app", "terminal.open_url_failed url={url}");
            }
          });
        }
        return;
      }
      down_pressed.set(Some(MouseButton::Left));
      down_entry.session.mouse(gesture_at(
        &down_family.get(),
        down_size.get(),
        event.position.x.0,
        event.position.y.0,
        MouseAction::Press {
          button: MouseButton::Left,
          click_count: event.clicks.max(1) as usize,
        },
        gesture_modifiers(event.modifiers),
      ));
    })
    .on_press_up(move |event: &PressEvent| {
      up_pressed.set(None);
      up_entry.session.mouse(gesture_at(
        &up_family.get(),
        up_size.get(),
        event.position.x.0,
        event.position.y.0,
        MouseAction::Release(MouseButton::Left),
        gesture_modifiers(event.modifiers),
      ));
    })
    .on_context_menu(move |event: &ContextMenuEvent| {
      let modifiers = gesture_modifiers(event.modifiers);
      right_entry.session.mouse(gesture_at(
        &right_family.get(),
        right_size.get(),
        event.position.x.0,
        event.position.y.0,
        MouseAction::Press {
          button: MouseButton::Right,
          click_count: 1,
        },
        modifiers,
      ));
      right_entry.session.mouse(gesture_at(
        &right_family.get(),
        right_size.get(),
        event.position.x.0,
        event.position.y.0,
        MouseAction::Release(MouseButton::Right),
        modifiers,
      ));
    })
    .on_mouse_move(move |event: &MouseEvent| {
      // 悬停链接：只提升下划线与指针形状；变化时才推进 nsh 的行版本。
      let hovered = link_at(
        &move_snapshot,
        &move_family.get(),
        move_size.get(),
        move_line_height.get(),
        move_grid_height.get(),
        event.position.x.0,
        event.position.y.0,
      );
      let changed = *move_hovered.borrow() != hovered;
      if changed {
        *move_hovered.borrow_mut() = hovered;
        if let Some(api) = move_term.api::<TerminalApi>() {
          api.write(String::new());
        }
      }
      let Some(button) = move_pressed.get().or(event.pressed_button.and_then(map_button)) else {
        return;
      };
      move_entry.session.mouse(gesture_at(
        &move_family.get(),
        move_size.get(),
        event.position.x.0,
        event.position.y.0,
        MouseAction::Motion(Some(button)),
        gesture_modifiers(event.modifiers),
      ));
    })
    .on_mouse_leave(move |_: &MouseEvent| {
      let changed = leave_hovered.borrow_mut().take().is_some();
      if changed && let Some(api) = leave_term.api::<TerminalApi>() {
        api.write(String::new());
      }
    })
    .on_wheel(move |event: &WheelEvent| {
      let (cell_width, cell_height) = cell_pixels(&wheel_family.get(), wheel_size.get());
      let (dx, dy) = match event.delta {
        nsh_core::WheelDelta::Lines(p) => (p.x, p.y),
        nsh_core::WheelDelta::Points(p) => (p.x.0 / cell_width.max(1) as f32, p.y.0 / cell_height.max(1) as f32),
      };
      let (mut rest_x, mut rest_y) = wheel_remainder.get();
      rest_x += dx;
      rest_y += dy;
      let lines_x = rest_x.trunc();
      let lines_y = rest_y.trunc();
      rest_x -= lines_x;
      rest_y -= lines_y;
      wheel_remainder.set((rest_x, rest_y));
      if lines_x == 0.0 && lines_y == 0.0 {
        return;
      }
      let modifiers = gesture_modifiers(event.modifiers);
      if lines_y != 0.0 {
        let up = lines_y < 0.0;
        if let Some(snapshot) = wheel_snapshot.borrow().as_ref() {
          let offset = snapshot.display_offset as i32;
          if offset == 0 {
            wheel_anchor.set(None);
            wheel_marker_alpha.set(0.0);
          } else {
            if wheel_anchor.get().is_none() || wheel_last_up.get() != up {
              let rows = snapshot.rows.len() as i32;
              wheel_anchor.set(Some(if up { -offset } else { rows - 1 - offset }));
            }
            wheel_last_up.set(up);
            wheel_marker_at.set(Some(std::time::Instant::now()));
            wheel_marker_alpha.set(1.0);
            let at = wheel_marker_at.clone();
            let alpha = wheel_marker_alpha;
            set_timeout(Duration::from_millis(1000), move || {
              if at.get().is_some() {
                alpha.set(0.0);
              }
            });
          }
        }
        let direction = if lines_y < 0.0 {
          WheelDirection::Up
        } else {
          WheelDirection::Down
        };
        wheel_entry.session.mouse(gesture_at(
          &wheel_family.get(),
          wheel_size.get(),
          event.position.x.0,
          event.position.y.0,
          MouseAction::Wheel(direction, lines_y.abs() as i32),
          modifiers,
        ));
      }
      if lines_x != 0.0 {
        let direction = if lines_x < 0.0 {
          WheelDirection::Left
        } else {
          WheelDirection::Right
        };
        wheel_entry.session.mouse(gesture_at(
          &wheel_family.get(),
          wheel_size.get(),
          event.position.x.0,
          event.position.y.0,
          MouseAction::Wheel(direction, lines_x.abs() as i32),
          modifiers,
        ));
      }
    })
    .child(
      view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .test_id(&format!("terminal-grid:{pane}"))
        // 网格内边距 6pt 是 ADR-064 的绘制/命中/PTY 同源口径，不并入间距档位。
        .p(px(6.0))
        .element_ref(&term_focus_ref)
        .child(image_layer_view(
          &image_snapshot,
          image_revision,
          ImageLayer::BelowBackground,
          &image_cache,
          font_family,
          font_size,
          line_height,
          grid_height,
        ))
        .child(image_layer_view(
          &image_snapshot,
          image_revision,
          ImageLayer::BelowText,
          &image_cache,
          font_family,
          font_size,
          line_height,
          grid_height,
        ))
        .child(dynamic(move || {
          // nsh Terminal 的字体度量在挂载时进入虚拟列表；仅更新 props 不会
          // 重排已挂载的列表。字体/行高变化时换掉承载它的父节点 key，强制
          // 重建 Terminal（快照仍由 entry 持有，重建只影响视图侧列表）。
          let key = format!(
            "{}-{}-{}",
            font_family.get().unwrap_or_default(),
            font_size.get(),
            line_height.get()
          );
          let data_entry = data_entry.clone();
          let resize_entry = resize_entry.clone();
          view().key(key).flex_1().min_h(px(0.0)).flex_col().child(
            terminal()
              .component_ref(&term)
              .test_id(&format!("terminal-view:{pane}"))
              .flex_1()
              .scrollback(0u32)
              .font_family(move || font_family.get().map(SharedString::from))
              .font_size(move || px(font_size.get()))
              .line_height(move || px(line_height.get()))
              .cursor_class(move || {
                let shape = match cursor_shape.get() {
                  CursorKind::Block => "bg-foreground/50",
                  CursorKind::Beam => "bg-foreground w-0.5",
                  CursorKind::Underline => "bg-foreground h-0.5",
                };
                Some(SharedString::from(if blink_enabled.get() && !blink_on.get() {
                  format!("{shape} opacity-0")
                } else {
                  shape.to_owned()
                }))
              })
              .on_data(move |data: &SharedString| {
                // 键入复位为亮：与 GPUI 基线一致，程序输出不打断闪烁。
                blink_on.set(true);
                data_entry.write(data.as_str());
              })
              .on_resize(move |event: &nsh_base::TerminalEvent| {
                if let nsh_base::TerminalEvent::Resize(cols, rows) = event {
                  let (width, height) = cell_pixels(&font_family.get(), font_size.get());
                  resize_entry.resize(*cols as usize, *rows as usize, width, height);
                }
              }),
          )
        }))
        // 块元素/制表线几何层：字形已在 SnapshotEmulator 里隐藏，这里按格
        // 画矩形与灰度；不参与命中测试，鼠标仍落到终端。
        .child(
          canvas(move || {
            let _ = geometry_revision.get();
            let snapshot = geometry_snapshot.borrow();
            let Some(snapshot) = snapshot.as_ref() else {
              return Painter::new();
            };
            if snapshot.rows.is_empty() {
              return Painter::new();
            }
            let cell_width = cell_width_pixels(&font_family.get(), font_size.get()).max(1.0);
            let line_height = line_height.get().max(1.0);
            let grid_top = (grid_height.get() - snapshot.rows.len() as f32 * line_height).max(0.0);
            let mut painter = Painter::new();
            for (row, runs) in snapshot.rows.iter().enumerate() {
              let mut column = 0usize;
              for run in runs {
                if block_run_uses_geometry(run) {
                  let color = if run.selected || (run.cursor && snapshot.cursor_shape == CursorKind::Block) {
                    run.background
                  } else {
                    run.foreground
                  };
                  for (offset, ch) in run.text.chars().enumerate() {
                    if let Some(geometry) = crate::terminal_geometry::block_geometry(ch) {
                      painter = paint_block_geometry(
                        painter,
                        geometry,
                        (column + offset) as f32 * cell_width,
                        grid_top + row as f32 * line_height,
                        cell_width,
                        line_height,
                        color,
                      );
                    }
                  }
                }
                column += run.columns;
              }
            }
            painter
          })
          .absolute()
          .top(px(6.0))
          .bottom(px(6.0))
          .left(px(6.0))
          .right(px(6.0))
          .pointer_events(PointerEvents::None)
          .on_layout(move |bounds: &Bounds<Points>| grid_height.set(bounds.size.height.0)),
        )
        .child(image_layer_view(
          &image_snapshot,
          image_revision,
          ImageLayer::AboveText,
          &image_cache,
          font_family,
          font_size,
          line_height,
          grid_height,
        )),
    )
    // 终端真正持焦时才挂按键接管表；失焦/切格/模态打开即卸载，绑定随
    // 组件 owner 一起移除，侧栏与搜索框的按键不会被终端抢走。
    .child(when(
      move || keys_active.get(),
      move || terminal_key_forwarder().entry_id(entry_id).option_text(false),
    ))
    .child(when(
      move || keys_active.get() && apple && (key_state.option_as_alt.get() || kitty.get()),
      move || terminal_key_forwarder().entry_id(entry_id).option_text(true),
    ))
    // 回看标记画在左侧 6px 留白里；滚动停止 1s 后淡出。
    .child(
      canvas(move || {
        let _ = geometry_revision.get();
        let alpha = marker_alpha.get();
        if alpha <= 0.0 {
          return Painter::new();
        }
        let Some(anchor) = scroll_anchor.get() else {
          return Painter::new();
        };
        let snapshot = marker_snapshot.borrow();
        let Some(snapshot) = snapshot.as_ref() else {
          return Painter::new();
        };
        let row = anchor + snapshot.display_offset as i32;
        if row < 0 || row as usize >= snapshot.rows.len() {
          return Painter::new();
        }
        let line_height = line_height.get().max(1.0);
        let grid_top = (grid_height.get() - snapshot.rows.len() as f32 * line_height).max(0.0);
        let marker = zhimaterm_ui::theme::tokens().scroll_marker;
        let rgb = (marker >> 8) & 0x00ff_ffff;
        let a = ((marker & 0xff) as f32 * alpha) as u32;
        Painter::new()
          .fill_color(Hsla::from(nsh_core::color::rgba((rgb << 8) | a)))
          .fill_rect(px(1.0), grid_top + row as f32 * line_height, px(4.0), line_height)
      })
      .absolute()
      .left_0()
      .top(px(6.0))
      .bottom(px(6.0))
      .w(px(6.0))
      .pointer_events(PointerEvents::None),
    )
    .child(dynamic({
      let state = notice_state.clone();
      let entry = notice_entry.clone();
      move || session_notice(&state, &entry, tab, pane)
    }))
    .child(when(
      {
        let focused = focused.clone();
        move || focused() && multi_pane
      },
      move || {
        view()
          .test_id(&format!("pane-focus-ring:{pane}"))
          .absolute()
          .top_0()
          .bottom_0()
          .left_0()
          .right_0()
          .border_2()
          .border_color(move || color(zhimaterm_ui::theme::tokens().border_focus))
          .into_element()
      },
    ))
    .child(when(
      {
        let state = search_state.clone();
        let focused = focused.clone();
        move || state.search_open.get() && focused()
      },
      {
        let state = search_state.clone();
        let entry = search_entry.clone();
        let input = search_input;
        move || crate::shell::search_overlay(&state, &entry, &input)
      },
    ))
    .child(when(
      {
        let entry = entry.clone();
        move || entry.forward_open.get()
      },
      {
        let state = state.clone();
        let entry = entry.clone();
        move || forward_panel(&state, &entry)
      },
    ))
}

/// 终端格右上角的运行中转发浮层：规则状态、增删与回写开关。
fn forward_panel(state: &Rc<AppState>, entry: &Rc<crate::state::SessionEntry>) -> AnyElement {
  let entry_id = entry.id;
  let rules = entry.forward_rules;
  let agent_error = entry.forward_agent_error;
  let save = entry.forward_save;
  let close_entry = entry.clone();
  let add_state = state.clone();
  let save_state = state.clone();
  let rules_state = state.clone();
  floating_card()
    .absolute()
    .top(px(40.0))
    .right(px(12.0))
    .w(px(340.0))
    .p_3()
    // 浮层限高，规则多时列表内滚，不无限向下生长盖住终端。
    .max_h(px(480.0))
    .gap_2()
    .flex_col()
    .on_press(|| {})
    .child(
      view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
          text("端口转发")
            .flex_1()
            .text_size(text_body())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || color(zhimaterm_ui::theme::tokens().fg)),
        )
        .child(secondary_button("＋ 规则", move || {
          add_state.modal.set(crate::state::Modal::ForwardForm(entry_id))
        }))
        .child(icon_svg(icons::CLOSE, "关闭转发浮层", move || {
          close_entry.forward_open.set(false)
        })),
    )
    .child(dynamic(move || {
      let rows = rules.get();
      if rows.is_empty() {
        return view()
          .child(
            text("还没有转发规则")
              .text_size(text_caption())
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
            .children(rows.into_iter().map(|rule_view| {
              let rule_id = rule_view.rule.id;
              let state = rules_state.clone();
              let status = if let Some(reason) = rule_view.failed {
                format!("失败：{reason}")
              } else if rule_view.closed {
                "已关闭".to_owned()
              } else if let Some(port) = rule_view.listening {
                if rule_view.active > 0 {
                  format!("监听 {port} · {} 个连接", rule_view.active)
                } else {
                  format!("监听 {port}")
                }
              } else {
                "等待监听".to_owned()
              };
              view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                  text(format!("{} · {status}", rule_view.rule.label()))
                    .flex_1()
                    .min_w(px(0.0))
                    .number_of_lines(2)
                    .text_size(text_caption())
                    .text_color(move || color(zhimaterm_ui::theme::tokens().fg_secondary)),
                )
                .child(icon_svg(icons::CLOSE, "删除转发规则", move || {
                  match state.remove_forward(entry_id, rule_id) {
                    Ok(()) => {
                      if save.get_untracked()
                        && let Err(message) = state.persist_forwards(entry_id)
                      {
                        state.set_toast(message);
                      }
                    }
                    Err(message) => state.set_toast(message),
                  }
                }))
                .into_element()
            }))
            .into_element(),
        )
        .into_element()
    }))
    .child(dynamic(move || match agent_error.get() {
      Some(reason) => text(format!("agent 转发失败：{reason}"))
        .text_size(text_caption())
        .text_color(move || color(zhimaterm_ui::theme::tokens().danger_text))
        .into_element(),
      None => view().into_element(),
    }))
    .child(
      view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(view().flex_1())
        .child(secondary_button(
          move || {
            if save.get() {
              "已保存到连接".to_owned()
            } else {
              "保存到连接".to_owned()
            }
          },
          move || {
            let next = !save.get_untracked();
            save.set(next);
            if next && let Err(message) = save_state.persist_forwards(entry_id) {
              save_state.set_toast(message);
            }
          },
        )),
    )
    .into_element()
}

/// 终端按键接管组件：只在终端持焦时挂载，卸载时 nsh 会随 owner 移除绑定。
#[derive(Clone, PartialEq, Props)]
pub struct TerminalKeyForwarderProps {
  pub entry_id: usize,
  /// true = macOS Option 文本键组；false = 常驻组。
  pub option_text: bool,
}

#[component]
fn TerminalKeyForwarder(props: TerminalKeyForwarderProps) -> impl IntoElement {
  let state = use_context::<Rc<AppState>>().expect("AppState is provided by the root");
  let Some(entry) = state.entry_by_id(props.entry_id) else {
    return view();
  };
  let term = use_context::<ComponentRef<Terminal>>().expect("the pane provides its terminal ref");
  let registered = stored(false);
  if !registered.with(|done| *done) {
    registered.with(|done| *done = true);
    let keys = if props.option_text {
      crate::terminal_input::option_alt(nsh_core::element::os())
    } else {
      crate::terminal_input::always(nsh_core::element::apple_keys(), nsh_core::element::os())
    };
    for key in keys {
      let entry = entry.clone();
      let input = key.input;
      let clears_input = key.clears_input;
      on_key_with(
        &key.stroke,
        nsh_core::element::KeyOptions {
          when: When::Always,
          repeat: true,
          over_focused: OverFocused::Always,
          ..Default::default()
        },
        move |_| {
          if entry.session.key(input.clone()).is_err() {
            log::warn!(target: "zhimaterm_app", "terminal.key_rejected");
            return;
          }
          // Enter 家族转发后清掉 nsh 隐藏输入的缓冲区，避免下一次行编辑键
          // 基于旧文本多发字节（与 nsh 自己处理 `\r` 的行为一致）。
          if clears_input && let Some(api) = term.api::<TerminalApi>() {
            api.clear_input();
          }
        },
      );
    }
  }
  view()
}

fn session_notice(
  state: &Rc<AppState>,
  entry: &Rc<crate::state::SessionEntry>,
  tab: usize,
  pane: PaneId,
) -> AnyElement {
  if let Some(record) = entry.agent_offer.get() {
    let tool = record.tool.clone();
    let restore_entry = entry.clone();
    let restore_record = record.clone();
    let ignore_entry = entry.clone();
    let ignore_record = record;
    return view()
      .flex_none()
      .px_3()
      .py_2()
      .gap_2()
      .flex_row()
      .items_center()
      .border_t_1()
      .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
      .bg(move || color(zhimaterm_ui::theme::tokens().bg_warn))
      .child(
        text(format!("检测到未结束的 {tool} 会话，可恢复上次工作。"))
          .flex_1()
          .text_size(text_meta())
          .text_color(move || color(zhimaterm_ui::theme::tokens().warn_strong)),
      )
      .child(secondary_button("忽略", move || {
        let _ = ignore_entry.session.discard_agent_record(ignore_record.identity());
        ignore_entry.agent_offer.set(None);
      }))
      .child(primary_button("恢复", move || {
        match restore_entry.session.resume_agent(restore_record.clone()) {
          Ok(()) => restore_entry.agent_offer.set(None),
          Err(error) => log::warn!(target: "zhimaterm_app", "agent.resume_failed error={error}"),
        }
      }))
      .into_element();
  }
  let status = entry.status.get();
  let message = match &status {
    crate::state::SessionStatus::Starting => Some("正在连接…".to_owned()),
    crate::state::SessionStatus::Failed(message)
    | crate::state::SessionStatus::Exited(message)
    | crate::state::SessionStatus::Disconnected(message) => Some(message.clone()),
    crate::state::SessionStatus::Running => None,
  };
  let Some(message) = message else {
    return view().into_element();
  };
  let over = status.is_over();
  let reconnect_state = state.clone();
  let close_state = state.clone();
  let entry_id = entry.id;
  let ssh = matches!(entry.kind, crate::state::SessionKind::Ssh { .. });
  view()
    .flex_none()
    .px_3()
    .py_2()
    .gap_2()
    .flex_row()
    .items_center()
    .border_t_1()
    .border_color(move || color(zhimaterm_ui::theme::tokens().border_subtle))
    .bg(move || color(zhimaterm_ui::theme::tokens().bg_panel))
    .child(
      text(message)
        .flex_1()
        .number_of_lines(2)
        .text_size(text_meta())
        .text_color(move || {
          if over {
            color(zhimaterm_ui::theme::tokens().danger_text)
          } else {
            color(zhimaterm_ui::theme::tokens().fg_secondary)
          }
        }),
    )
    .children((over && ssh).then(|| {
      primary_button("重连", move || {
        if let Err(message) = reconnect_state.reconnect_entry(entry_id) {
          reconnect_state.set_toast(message);
        }
      })
      .into_element()
    }))
    .children(over.then(|| {
      secondary_button("关闭", move || {
        close_state.close_pane(tab, pane);
      })
      .into_element()
    }))
    .into_element()
}

fn map_button(button: nsh_core::MouseButton) -> Option<MouseButton> {
  match button {
    nsh_core::MouseButton::Left => Some(MouseButton::Left),
    nsh_core::MouseButton::Right => Some(MouseButton::Right),
    nsh_core::MouseButton::Middle => Some(MouseButton::Middle),
    _ => None,
  }
}

fn gesture_modifiers(modifiers: nsh_core::keymap::Modifiers) -> GestureModifiers {
  GestureModifiers {
    shift: modifiers.shift,
    alt: modifiers.alt,
    control: modifiers.ctrl,
  }
}

/// 把格内坐标换算成终端格；6px 是网格外留白。
fn gesture_at(
  family: &Option<String>,
  font_size: f32,
  x: f32,
  y: f32,
  action: MouseAction,
  modifiers: GestureModifiers,
) -> MouseGesture {
  let (cell_width, cell_height) = cell_pixels(family, font_size);
  let cell_width = cell_width.max(1) as f32;
  let cell_height = cell_height.max(1) as f32;
  let x = (x - 6.0).max(0.0) / cell_width;
  let y = (y - 6.0).max(0.0) / cell_height;
  MouseGesture {
    action,
    column: x.floor() as usize,
    row: y.floor() as usize,
    side: if x.fract() < 0.5 {
      CellSide::Left
    } else {
      CellSide::Right
    },
    modifiers,
  }
}

/// 与 nsh Terminal 同源的格宽（未取整）：overlay 与命中测试都用它。
fn cell_width_pixels(family: &Option<String>, font_size: f32) -> f32 {
  let family = family.as_deref().unwrap_or("monospace");
  let css = format!("{}px {}", font_size, family);
  measure_text(&css, "0000000000").0 / 10.0
}

fn paint_block_geometry(
  painter: Painter,
  geometry: crate::terminal_geometry::BlockGeometry,
  x: f32,
  y: f32,
  width: f32,
  height: f32,
  rgb: u32,
) -> Painter {
  use crate::terminal_geometry::BlockGeometry;
  match geometry {
    BlockGeometry::Rect(rx, ry, rw, rh) => painter.fill_color(Hsla::from(nsh_core::color::rgb(rgb))).fill_rect(
      x + rx * width,
      y + ry * height,
      rw * width,
      rh * height,
    ),
    BlockGeometry::Rects(rects) => {
      let mut painter = painter.fill_color(Hsla::from(nsh_core::color::rgb(rgb)));
      for (rx, ry, rw, rh) in rects {
        painter = painter.fill_rect(x + rx * width, y + ry * height, rw * width, rh * height);
      }
      painter
    }
    BlockGeometry::Shade(alpha) => painter
      .fill_color(Hsla::from(nsh_core::color::rgba((rgb << 8) | u32::from(alpha))))
      .fill_rect(x, y, width, height),
  }
}

/// kitty 图像的一层：动态重建元素，但 ImageSrc 按 (image_id, generation,
/// source) 缓存，避免每帧把同一张位图重新上传给平台。
#[allow(clippy::too_many_arguments)]
fn image_layer_view(
  snapshot: &Rc<RefCell<Option<TerminalSnapshot>>>,
  revision: Signal<u64>,
  layer: ImageLayer,
  cache: &ImageCache,
  family: Signal<Option<String>>,
  font_size: Signal<f32>,
  line_height: Signal<f32>,
  grid_height: Signal<f32>,
) -> AnyElement {
  let snapshot = snapshot.clone();
  let cache = cache.clone();
  dynamic(move || {
    let _ = revision.get();
    let borrowed = snapshot.borrow();
    let Some(snapshot) = borrowed.as_ref() else {
      return view()
        .absolute()
        .top(px(6.0))
        .bottom(px(6.0))
        .left(px(6.0))
        .right(px(6.0))
        .into_element();
    };
    let cell_width = cell_width_pixels(&family.get(), font_size.get()).max(1.0);
    let line_height = line_height.get().max(1.0);
    let grid_top = (grid_height.get() - snapshot.rows.len() as f32 * line_height).max(0.0);
    let mut placements: Vec<&ImagePlacement> = snapshot
      .images
      .iter()
      .filter(|placement| placement.layer == layer)
      .collect();
    placements.sort_by_key(|placement| placement.z);
    let children = placements.into_iter().filter_map(|placement| {
      let source = cached_image_source(placement, &cache)?;
      let x = placement.viewport_col as f32 * cell_width + placement.cell_offset_x as f32;
      let y = grid_top + placement.viewport_row as f32 * line_height + placement.cell_offset_y as f32;
      Some(
        image(source)
          .absolute()
          .left(px(x))
          .top(px(y))
          .w(px(placement.pixel_width as f32))
          .h(px(placement.pixel_height as f32))
          .pointer_events(PointerEvents::None)
          .into_element(),
      )
    });
    view()
      .absolute()
      .top(px(6.0))
      .bottom(px(6.0))
      .left(px(6.0))
      .right(px(6.0))
      .pointer_events(PointerEvents::None)
      .children(children)
      .into_element()
  })
}

fn cached_image_source(placement: &ImagePlacement, cache: &ImageCache) -> Option<ImageSrc> {
  let key = (placement.image_id, placement.generation, placement.source);
  if let Some(source) = cache.borrow().get(&key) {
    return Some(source.clone());
  }
  let bitmap = &placement.bitmap;
  let source = placement.source;
  let x = source.x.min(bitmap.width);
  let y = source.y.min(bitmap.height);
  let width = source.width.min(bitmap.width.saturating_sub(x));
  let height = source.height.min(bitmap.height.saturating_sub(y));
  if width == 0 || height == 0 {
    return None;
  }
  let pixels: Arc<[u8]> = if width == bitmap.width && height == bitmap.height && x == 0 && y == 0 {
    bitmap.pixels.clone()
  } else {
    let mut cropped = Vec::with_capacity((width * height * 4) as usize);
    for row in 0..height {
      let start = (((y + row) * bitmap.width) + x) as usize * 4;
      cropped.extend_from_slice(&bitmap.pixels[start..start + width as usize * 4]);
    }
    Arc::from(cropped)
  };
  let source = ImageSrc::rgba(width, height, pixels);
  cache.borrow_mut().insert(key, source.clone());
  Some(source)
}

/// 指针落点的链接：坐标相对格视图，先减 6px 留白，再按 nsh 的底部对齐
/// 规则换算行列；落点不在任何 run 上时返回 None。
#[allow(clippy::too_many_arguments)]
fn link_at(
  snapshot: &Rc<RefCell<Option<TerminalSnapshot>>>,
  family: &Option<String>,
  font_size: f32,
  line_height: f32,
  grid_height: f32,
  x: f32,
  y: f32,
) -> Option<TerminalLink> {
  let snapshot = snapshot.borrow();
  let snapshot = snapshot.as_ref()?;
  if snapshot.rows.is_empty() {
    return None;
  }
  let cell_width = cell_width_pixels(family, font_size).max(1.0);
  let line_height = line_height.max(1.0);
  let x = (x - 6.0).max(0.0);
  let y = (y - 6.0).max(0.0);
  let grid_top = (grid_height - snapshot.rows.len() as f32 * line_height).max(0.0);
  let row_y = y - grid_top;
  if row_y < 0.0 {
    return None;
  }
  let row = (row_y / line_height).floor() as usize;
  let column = (x / cell_width).floor() as usize;
  let mut start = 0usize;
  for run in snapshot.rows.get(row)? {
    if column >= start && column < start + run.columns {
      return run.link.clone();
    }
    start += run.columns;
  }
  None
}

fn cell_pixels(family: &Option<String>, font_size: f32) -> (u16, u16) {
  let family = family.as_deref().unwrap_or("monospace");
  let css = format!("{}px {}", font_size, family);
  let width = measure_text(&css, "0000000000").0 / 10.0;
  (
    width.round().clamp(1.0, u16::MAX as f32) as u16,
    zhimaterm_base::font::line_height(font_size)
      .round()
      .clamp(1.0, u16::MAX as f32) as u16,
  )
}

#[cfg(test)]
mod tests {
  use std::cell::RefCell;
  use std::rc::Rc;
  use std::sync::Arc;

  use nsh_base::TerminalEmulator;
  use zhimaterm_terminal::TerminalModel;

  use super::SnapshotEmulator;

  fn emulator(script: &[u8]) -> SnapshotEmulator {
    let mut model = TerminalModel::new(10, 3);
    model.set_scheme(Arc::new(zhimaterm_base::theme::default_theme().scheme));
    model.advance(script);
    SnapshotEmulator::with_hover(
      Rc::new(RefCell::new(Some(model.snapshot()))),
      Rc::new(RefCell::new(None)),
    )
  }

  /// worker 的快照逐行交给 nsh：文本、行数与光标位置必须与快照一致，
  /// 视图层不重新解析 VT（ADR-072）。
  #[test]
  fn snapshot_lines_are_exposed_to_the_terminal() {
    let emulator = emulator(b"hi\r\n");
    assert_eq!(emulator.line_count(), 3);
    assert_eq!(emulator.line(0).text(), "hi");
    assert_eq!(emulator.line(1).text().trim(), "");
    let cursor = emulator.cursor().expect("the cursor is visible");
    assert_eq!((cursor.col, cursor.row), (0, 1));
  }

  /// 输入模式随快照同步：bracketed paste 由 worker 解析，UI 侧只读消费。
  #[test]
  fn input_modes_follow_the_worker_state() {
    let emulator = emulator(b"\x1b[?2004h");
    assert!(emulator.modes().bracketed_paste);
  }

  /// 块元素/制表线只在不带装饰时交给几何层；带下划线/删除线的 run 仍画
  /// 字形，避免几何与装饰线叠两层。
  #[test]
  fn block_runs_use_geometry_only_when_undecorated() {
    let mut model = TerminalModel::new(10, 3);
    model.advance("─\x1b[4m─\x1b[0m\x1b[9m─\x1b[0m".as_bytes());
    let snapshot = model.snapshot();
    let runs = &snapshot.rows[0];
    assert!(runs[0].block);
    assert!(super::block_run_uses_geometry(&runs[0]));
    assert!(
      !runs
        .iter()
        .filter(|run| run.block)
        .skip(1)
        .any(super::block_run_uses_geometry),
      "带下划线/删除线的块 run 不能隐藏字形"
    );
  }
}
